//! Cashu ecash payment rails: Direct / P2PK (`cashu_direct`) and Cashu → Lightning melt (`cashu_lightning`).

use crate::services::payments::asset::AssetAmount;
use crate::services::payments::coordinator::{
    AvailableRailOption, CoordinatorPayOutcome, PaymentTarget, RailReadiness,
};
use crate::services::payments::rails::lightning::{has_lightning_route, validate_bolt11_for_target};
use nostrblue_protocol::nip99_commerce::format_int_commas;
use nostrblue_protocol::wallet_keys::{rail_ids, PaymentRailSpec};

/// Preview result for melting Cashu proofs to pay a BOLT11 invoice.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CashuMeltPreview {
    pub mint_url: String,
    pub quote_id: String,
    pub amount_sats: u64,
    pub fee_reserve_sats: u64,
}

/// Pick the best Cashu mint for paying `amount_sats` (preferring shared mints
/// when `preferred_mints` is non-empty, otherwise highest-balance funded mint).
pub fn pick_cashu_mint(amount_sats: u64, preferred_mints: &[String]) -> Option<(String, u64)> {
    let user_mints = crate::stores::cashu::get_mints();
    if user_mints.is_empty() {
        return None;
    }
    let normalize = |u: &str| u.trim().trim_end_matches('/').to_ascii_lowercase();
    let preferred_norm: Vec<String> = preferred_mints.iter().map(|m| normalize(m)).collect();

    if !preferred_norm.is_empty() {
        let mut best_shared: Option<(String, u64)> = None;
        for m in &user_mints {
            if preferred_norm.contains(&normalize(m)) {
                let bal = crate::stores::cashu::get_mint_balance(m);
                if bal >= amount_sats && best_shared.as_ref().is_none_or(|(_, b)| bal > *b) {
                    best_shared = Some((m.clone(), bal));
                }
            }
        }
        if best_shared.is_some() {
            return best_shared;
        }
    }

    user_mints
        .into_iter()
        .map(|m| {
            let bal = crate::stores::cashu::get_mint_balance(&m);
            (m, bal)
        })
        .max_by_key(|(_, bal)| *bal)
}

/// Total Cashu balance across all configured mints.
pub fn total_cashu_balance_sats() -> u64 {
    crate::stores::cashu::get_mints()
        .iter()
        .map(|m| crate::stores::cashu::get_mint_balance(m))
        .sum()
}

/// Preview exact Cashu melt fee reserve before paying a BOLT11 invoice.
#[allow(dead_code)]
pub async fn preview_cashu_melt(
    mint_url: &str,
    bolt11: &str,
) -> Result<CashuMeltPreview, String> {
    let quote =
        crate::stores::cashu::create_melt_quote(mint_url.to_string(), bolt11.to_string()).await?;
    Ok(CashuMeltPreview {
        mint_url: mint_url.to_string(),
        quote_id: quote.quote_id,
        amount_sats: quote.amount,
        fee_reserve_sats: quote.fee_reserve,
    })
}

pub fn evaluate_direct(
    spec: &PaymentRailSpec,
    target: &PaymentTarget,
) -> Option<AvailableRailOption> {
    let accepts_direct =
        !target.recipient_cashu_mints.is_empty() || target.recipient_cashu_p2pk.is_some();
    if !accepts_direct {
        return None;
    }
    let picked = pick_cashu_mint(target.amount_sats, &target.recipient_cashu_mints);
    let (readiness, selected_mint) = match picked {
        Some((mint, bal)) if bal >= target.amount_sats => (
            RailReadiness::Ready {
                balance: Some(AssetAmount::sats(bal)),
                subtitle: "Direct P2PK ecash · 0 routing fee".to_string(),
            },
            Some(mint),
        ),
        Some((mint, bal)) => (
            RailReadiness::InsufficientBalance {
                balance: AssetAmount::sats(bal),
                required: AssetAmount::sats(target.amount_sats),
                subtitle: format!(
                    "Cashu balance: {} sats (need {})",
                    format_int_commas(bal),
                    format_int_commas(target.amount_sats)
                ),
            },
            Some(mint),
        ),
        None => (
            RailReadiness::NeedsSetup {
                action_label: "Open Cashu Wallet".to_string(),
                subtitle: "Add a Cashu mint in Wallet to pay with ecash".to_string(),
            },
            None,
        ),
    };
    Some(AvailableRailOption {
        rail_id: spec.id.to_string(),
        label: spec.label.to_string(),
        short_label: spec.short_label.to_string(),
        readiness,
        selected_mint,
    })
}

pub fn evaluate_lightning_melt(
    spec: &PaymentRailSpec,
    target: &PaymentTarget,
) -> Option<AvailableRailOption> {
    if !has_lightning_route(target) {
        return None;
    }
    let picked = pick_cashu_mint(target.amount_sats, &[]);
    let (readiness, selected_mint) = match picked {
        Some((mint, bal)) if bal >= target.amount_sats => (
            RailReadiness::Ready {
                balance: Some(AssetAmount::sats(bal)),
                subtitle: "Melts ecash to pay merchant Lightning invoice".to_string(),
            },
            Some(mint),
        ),
        Some((mint, bal)) => (
            RailReadiness::InsufficientBalance {
                balance: AssetAmount::sats(bal),
                required: AssetAmount::sats(target.amount_sats),
                subtitle: format!(
                    "Mint balance: {} sats (need {} + fee)",
                    format_int_commas(bal),
                    format_int_commas(target.amount_sats)
                ),
            },
            Some(mint),
        ),
        None => (
            RailReadiness::NeedsSetup {
                action_label: "Set up Cashu".to_string(),
                subtitle: "Fund a Cashu mint in Wallet to melt to Lightning".to_string(),
            },
            None,
        ),
    };
    Some(AvailableRailOption {
        rail_id: spec.id.to_string(),
        label: spec.label.to_string(),
        short_label: spec.short_label.to_string(),
        readiness,
        selected_mint,
    })
}

pub async fn pay_direct(
    target: &PaymentTarget,
    selected_mint: Option<&str>,
) -> CoordinatorPayOutcome {
    let rail_id = rail_ids::CASHU_DIRECT;
    let mint = selected_mint.map(str::to_string).or_else(|| {
        pick_cashu_mint(target.amount_sats, &target.recipient_cashu_mints).map(|(m, _)| m)
    });
    let Some(mint_url) = mint else {
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: "No funded Cashu mint available.".to_string(),
        };
    };
    let lock_pk = target
        .recipient_cashu_p2pk
        .as_deref()
        .or(target.recipient_pubkey.as_deref());
    let token_res = match lock_pk {
        Some(pk) if !pk.trim().is_empty() => {
            crate::stores::cashu::send_tokens_p2pk(
                mint_url.clone(),
                target.amount_sats,
                pk.to_string(),
                None,
                false,
            )
            .await
        }
        _ => crate::stores::cashu::send_tokens(mint_url.clone(), target.amount_sats).await,
    };
    match token_res {
        Ok(token) => CoordinatorPayOutcome::Paid {
            rail_id: rail_id.to_string(),
            proof_medium: "cashu".to_string(),
            proof: token,
            reference: Some(mint_url),
            fee: Some(AssetAmount::sats(0)),
        },
        Err(reason) => CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason,
        },
    }
}

pub async fn pay_lightning_melt(
    target: &PaymentTarget,
    selected_mint: Option<&str>,
) -> CoordinatorPayOutcome {
    let rail_id = rail_ids::CASHU_LIGHTNING;
    let Some(invoice) = target.bolt11.as_deref() else {
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: "No Lightning invoice available to melt Cashu proofs.".to_string(),
        };
    };
    if let Err(err) = validate_bolt11_for_target(invoice, target) {
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: err,
        };
    }
    let mint = selected_mint
        .map(str::to_string)
        .or_else(|| pick_cashu_mint(target.amount_sats, &[]).map(|(m, _)| m));
    let Some(mint_url) = mint else {
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: "No funded Cashu mint available.".to_string(),
        };
    };
    let quote = match crate::stores::cashu::create_melt_quote(mint_url.clone(), invoice.to_string())
        .await
    {
        Ok(q) => q,
        Err(reason) => {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason,
            };
        }
    };
    match crate::stores::cashu::melt_tokens(mint_url, quote.quote_id).await {
        Ok((true, preimage, fee_paid)) => CoordinatorPayOutcome::Paid {
            rail_id: rail_id.to_string(),
            proof_medium: "lightning".to_string(),
            proof: preimage
                .filter(|p| p.len() == 64 && p.chars().all(|c| c.is_ascii_hexdigit()))
                .unwrap_or_else(|| "manual_payment".to_string()),
            reference: None,
            fee: Some(AssetAmount::sats(fee_paid)),
        },
        Ok((false, _, _)) => CoordinatorPayOutcome::Ambiguous {
            rail_id: rail_id.to_string(),
            reason: "Cashu melt is still pending confirmation at the mint.".to_string(),
        },
        Err(reason) => CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: false,
            reason,
        },
    }
}
