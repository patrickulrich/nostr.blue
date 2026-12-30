//! Cashu ecash payment rails: Direct / P2PK (`cashu_direct`) and Cashu → Lightning melt (`cashu_lightning`).
//!
//! **Multi-unit policy**: `PaymentCoordinator` targets `PaymentAsset::BtcSats`
//! (Nostr zaps, marketplace orders, BUD-07 payments). Both Cashu coordinator rails
//! intentionally inspect and spend **strictly `"sat"`** balances via
//! [`crate::stores::cashu::get_mint_spendable_balance`], `send_tokens*_with_fee`,
//! and `create_melt_quote` — never silently converting or melting USD/EUR ecash
//! balances for BTC-denominated payments. Users who wish to pay a Lightning invoice
//! from USD/EUR ecash can do so explicitly via the Cashu Send Lightning modal where
//! the mint's FX quote is displayed upfront.

use crate::services::payments::asset::AssetAmount;
use crate::services::payments::coordinator::{
    AvailableRailOption, CoordinatorPayOutcome, PaymentTarget, RailReadiness,
};
use crate::services::payments::rails::lightning::{has_lightning_route, validate_bolt11_for_target};
use nostrblue_protocol::nip99_commerce::format_int_commas;
use nostrblue_protocol::wallet_keys::{rail_ids, PaymentRailSpec};

pub use nostrblue_core::services::payments::coordinator::CashuMeltPreview;

use crate::stores::cashu::{mint_matches, normalize_mint_url};

fn select_shared_mint_from(
    amount_sats: u64,
    recipient_mints: &[String],
    user_mints_with_balances: &[(String, u64)],
) -> Option<(String, u64)> {
    if recipient_mints.is_empty() || user_mints_with_balances.is_empty() {
        return None;
    }
    let preferred_norm: Vec<String> = recipient_mints
        .iter()
        .map(|m| normalize_mint_url(m))
        .collect();

    let mut best_funded: Option<(String, u64)> = None;
    let mut best_any_shared: Option<(String, u64)> = None;
    for (m, bal) in user_mints_with_balances {
        let bal = *bal;
        if preferred_norm.contains(&normalize_mint_url(m)) {
            if bal >= amount_sats && best_funded.as_ref().is_none_or(|(_, b)| bal > *b) {
                best_funded = Some((m.clone(), bal));
            }
            if best_any_shared.as_ref().is_none_or(|(_, b)| bal > *b) {
                best_any_shared = Some((m.clone(), bal));
            }
        }
    }
    best_funded.or(best_any_shared)
}

fn is_mint_accepted(selected: &str, accepted_mints: &[String]) -> bool {
    accepted_mints.iter().any(|m| mint_matches(m, selected))
}

fn sum_balances_saturating(balances: impl IntoIterator<Item = u64>) -> u64 {
    balances.into_iter().fold(0u64, u64::saturating_add)
}

/// Pick the best Cashu mint with spendable balance >= `amount_sats`,
/// strictly restricted to `recipient_mints` (normalized via `normalize_mint_url`).
/// Returns `None` if `recipient_mints` is empty or the user has no shared mint.
pub fn pick_shared_cashu_mint(amount_sats: u64, recipient_mints: &[String]) -> Option<(String, u64)> {
    if recipient_mints.is_empty() {
        return None;
    }
    let user_mints = crate::stores::cashu::get_mints();
    if user_mints.is_empty() {
        return None;
    }
    let user_with_balances: Vec<(String, u64)> = user_mints
        .into_iter()
        .map(|m| {
            let bal = crate::stores::cashu::get_mint_spendable_balance(&m);
            (m, bal)
        })
        .collect();
    select_shared_mint_from(amount_sats, recipient_mints, &user_with_balances)
}

/// Pick the best Cashu mint for paying `amount_sats` (preferring shared mints
/// when `preferred_mints` is non-empty, otherwise highest spendable-balance mint).
pub fn pick_cashu_mint(amount_sats: u64, preferred_mints: &[String]) -> Option<(String, u64)> {
    let user_mints = crate::stores::cashu::get_mints();
    if user_mints.is_empty() {
        return None;
    }
    if let Some((m, bal)) = pick_shared_cashu_mint(amount_sats, preferred_mints)
        && bal >= amount_sats
    {
        return Some((m, bal));
    }

    user_mints
        .into_iter()
        .map(|m| {
            let bal = crate::stores::cashu::get_mint_spendable_balance(&m);
            (m, bal)
        })
        .max_by_key(|(_, bal)| *bal)
}

/// Total spendable Cashu balance across all configured mints.
pub fn total_cashu_balance_sats() -> u64 {
    sum_balances_saturating(
        crate::stores::cashu::get_mints()
            .iter()
            .map(|m| crate::stores::cashu::get_mint_spendable_balance(m)),
    )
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
    // Direct Cashu requires an explicit list of recipient-accepted mints.
    // For person/merchant targets (where `recipient_pubkey` is set), a dedicated
    // NIP-61 `kind:10019` P2PK key (`recipient_cashu_p2pk`) is ALSO required so
    // we never lock ecash to a merchant's Nostr identity pubkey on an unaccepted mint.
    if target.recipient_cashu_mints.is_empty() {
        return None;
    }
    if target.recipient_pubkey.is_some()
        && target
            .recipient_cashu_p2pk
            .as_deref()
            .is_none_or(|k| k.trim().is_empty())
    {
        return None;
    }
    let user_mints = crate::stores::cashu::get_mints();
    let (readiness, selected_mint) = if user_mints.is_empty() {
        (
            RailReadiness::NeedsSetup {
                action_label: "Open Cashu Wallet".to_string(),
                subtitle: "Add a Cashu mint in Wallet to pay with ecash".to_string(),
            },
            None,
        )
    } else {
        match pick_shared_cashu_mint(target.amount_sats, &target.recipient_cashu_mints) {
            Some((mint, bal)) if bal >= target.amount_sats => (
                RailReadiness::Ready {
                    balance: Some(AssetAmount::sats(bal)),
                    subtitle: "Direct P2PK ecash on shared mint · 0 routing fee".to_string(),
                },
                Some(mint),
            ),
            Some((mint, bal)) => (
                RailReadiness::InsufficientBalance {
                    balance: AssetAmount::sats(bal),
                    required: AssetAmount::sats(target.amount_sats),
                    subtitle: format!(
                        "Shared mint balance: {} sats (need {})",
                        format_int_commas(bal),
                        format_int_commas(target.amount_sats)
                    ),
                },
                Some(mint),
            ),
            None => (
                RailReadiness::Incompatible {
                    reason: "None of your Cashu mints match the recipient's accepted mints."
                        .to_string(),
                },
                None,
            ),
        }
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
    if target.recipient_cashu_mints.is_empty() {
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: "Recipient has not published any accepted Cashu mints (kind 10019)."
                .to_string(),
        };
    }
    let mint = match selected_mint {
        Some(m) => {
            if !is_mint_accepted(m, &target.recipient_cashu_mints) {
                return CoordinatorPayOutcome::Failed {
                    rail_id: rail_id.to_string(),
                    before_publish: true,
                    reason: "Selected Cashu mint is not accepted by the recipient.".to_string(),
                };
            }
            Some(normalize_mint_url(m))
        }
        None => pick_shared_cashu_mint(target.amount_sats, &target.recipient_cashu_mints)
            .filter(|(_, bal)| *bal >= target.amount_sats)
            .map(|(m, _)| normalize_mint_url(&m)),
    };
    let Some(mint_url) = mint else {
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: "No funded Cashu mint shared with this recipient.".to_string(),
        };
    };
    // Never fall back to `recipient_pubkey` (Nostr identity key) when locking Cashu P2PK:
    // person/merchant P2PK payments require an explicit NIP-61 `recipient_cashu_p2pk`.
    // Bearer payments (e.g. BUD-07 402 challenges) leave both `recipient_pubkey` and
    // `recipient_cashu_p2pk` as `None`.
    let lock_pk = target
        .recipient_cashu_p2pk
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if target.recipient_pubkey.is_some() && lock_pk.is_none() {
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: "Recipient has not published a NIP-61 Cashu P2PK receiving key (kind 10019)."
                .to_string(),
        };
    }
    let token_res = match lock_pk {
        Some(pk) => {
            crate::stores::cashu::send::send_tokens_p2pk_with_fee(
                mint_url.clone(),
                target.amount_sats,
                pk.to_string(),
                None,
                false,
            )
            .await
        }
        None => {
            crate::stores::cashu::send::send_tokens_with_fee(
                mint_url.clone(),
                target.amount_sats,
            )
            .await
        }
    };
    match token_res {
        Ok((token, fee_sats)) => CoordinatorPayOutcome::Paid {
            rail_id: rail_id.to_string(),
            proof_medium: "cashu".to_string(),
            proof: token,
            reference: Some(mint_url),
            fee: Some(AssetAmount::sats(fee_sats)),
        },
        Err(reason) => CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason,
        },
    }
}

async fn discard_unexecuted_melt_quote(quote_id: &str) {
    use crate::stores::cashu::PendingMeltQuotesStoreStoreExt;
    use dioxus::prelude::WritableExt;
    let _ = crate::stores::cashu::internal::remove_melt_quote_from_db(quote_id).await;
    crate::stores::cashu::PENDING_MELT_QUOTES
        .resolve()
        .data()
        .write()
        .retain(|q| q.quote_id != quote_id);
}

async fn execute_validated_melt_quote(
    mint_url: String,
    quote_id: String,
    quote_amount_sats: u64,
    quote_fee_reserve_sats: u64,
    target: &PaymentTarget,
) -> CoordinatorPayOutcome {
    let rail_id = rail_ids::CASHU_LIGHTNING;
    if quote_amount_sats != target.amount_sats {
        discard_unexecuted_melt_quote(&quote_id).await;
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: format!(
                "Mint melt quote amount ({quote_amount_sats} sats) does not match expected payment ({} sats).",
                target.amount_sats
            ),
        };
    }
    // CDK 0.18.9 places no ceiling on mint-quoted `fee_reserve`; enforce a bounded
    // reserve cap (5% with a 50-sat floor for micro-payments and 10,000-sat hard cap)
    // so a malicious mint cannot drain funds via an exorbitant fee reserve.
    let max_fee_reserve = (target.amount_sats / 20).clamp(50, 10_000);
    if quote_fee_reserve_sats > max_fee_reserve {
        discard_unexecuted_melt_quote(&quote_id).await;
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: format!(
                "Mint melt fee reserve ({quote_fee_reserve_sats} sats) exceeds maximum safe cap ({max_fee_reserve} sats)."
            ),
        };
    }
    match crate::stores::cashu::melt_tokens(mint_url, quote_id).await {
        Ok(crate::stores::cashu::MeltExecutionOutcome::Paid { preimage, fee_paid }) => {
            CoordinatorPayOutcome::Paid {
                rail_id: rail_id.to_string(),
                proof_medium: "lightning".to_string(),
                proof: preimage
                    .filter(|p| p.len() == 64 && p.chars().all(|c| c.is_ascii_hexdigit()))
                    .unwrap_or_else(|| "manual_payment".to_string()),
                reference: None,
                fee: Some(AssetAmount::sats(fee_paid)),
            }
        }
        Ok(crate::stores::cashu::MeltExecutionOutcome::Pending { .. }) => {
            CoordinatorPayOutcome::Ambiguous {
                rail_id: rail_id.to_string(),
                reason: "Cashu melt is still pending confirmation at the mint.".to_string(),
            }
        }
        Ok(crate::stores::cashu::MeltExecutionOutcome::Ambiguous { reason, .. }) => {
            CoordinatorPayOutcome::Ambiguous {
                rail_id: rail_id.to_string(),
                reason: format!("Cashu melt outcome uncertain (do not retry until recovery completes): {reason}"),
            }
        }
        Ok(crate::stores::cashu::MeltExecutionOutcome::Failed { reason }) => {
            CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: false,
                reason,
            }
        }
        Err(reason) => CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason,
        },
    }
}

/// Execute a Lightning melt reusing an existing [`CashuMeltPreview`] quote ID
/// (prevents leaking a duplicate melt quote on the mint after fee preview).
#[allow(dead_code)]
pub async fn pay_lightning_melt_with_preview(
    target: &PaymentTarget,
    preview: &CashuMeltPreview,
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
    execute_validated_melt_quote(
        preview.mint_url.clone(),
        preview.quote_id.clone(),
        preview.amount_sats,
        preview.fee_reserve_sats,
        target,
    )
    .await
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
    execute_validated_melt_quote(
        mint_url,
        quote.quote_id,
        quote.amount,
        quote.fee_reserve,
        target,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_mint_selection_uses_canonical_mint_url_normalization() {
        let user_mints = vec![
            ("https://mint-a.example.com".to_string(), 200),
            ("https://mint-b.example.com/".to_string(), 1_500),
        ];
        // Recipient lists bare host without scheme and uppercase host with default :443 port.
        let recipient_mints = vec![
            "mint-a.example.com".to_string(),
            "https://MINT-B.EXAMPLE.COM:443/".to_string(),
        ];

        let picked = select_shared_mint_from(1_000, &recipient_mints, &user_mints)
            .expect("canonical normalization must match shared funded mint");
        assert_eq!(picked.0, "https://mint-b.example.com/");
        assert_eq!(picked.1, 1_500);

        assert!(is_mint_accepted("mint-b.example.com", &recipient_mints));
        assert!(is_mint_accepted("https://mint-a.example.com:443/", &recipient_mints));
        assert!(!is_mint_accepted("https://untrusted.example.com", &recipient_mints));
    }

    #[test]
    fn sum_balances_saturating_prevents_overflow() {
        assert_eq!(sum_balances_saturating([100, 250, 50]), 400);
        assert_eq!(sum_balances_saturating([u64::MAX - 10, 50]), u64::MAX);
    }

    #[test]
    fn coordinator_cashu_rails_never_spend_non_sat_units_for_btc_sats() {
        // A wallet with 0 sats (e.g. holding $50.00 USD ecash on the same mint)
        // must evaluate as 0 spendable sats for BTC coordinator payments.
        let user_sat_balances = vec![("https://mint.example.com".to_string(), 0u64)];
        let recipient_mints = vec!["https://mint.example.com".to_string()];

        let picked = select_shared_mint_from(1_000, &recipient_mints, &user_sat_balances);
        assert_eq!(
            picked,
            Some(("https://mint.example.com".to_string(), 0)),
            "0-sat mint must not appear funded for a 1,000 sat BTC payment"
        );
        assert!(picked.unwrap().1 < 1_000);
    }
}
