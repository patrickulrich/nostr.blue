//! Scruple SIP-0002 eCash payment rail (`scruple_ecash`).

use crate::services::payments::coordinator::{
    AvailableRailOption, CoordinatorPayOutcome, PaymentTarget,
};
use nostrblue_protocol::wallet_keys::{rail_ids, PaymentRailSpec};

#[cfg(feature = "scruple")]
use crate::services::payments::asset::AssetAmount;
#[cfg(feature = "scruple")]
use crate::services::payments::coordinator::RailReadiness;
#[cfg(feature = "scruple")]
use crate::stores::scruple::{self, ScrupleWalletStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
#[cfg(feature = "scruple")]
use dioxus::prelude::ReadableExt;
#[cfg(feature = "scruple")]
use nostrblue_protocol::scruple_tips::format_scruple_auto;

pub fn evaluate(
    spec: &PaymentRailSpec,
    target: &PaymentTarget,
) -> Option<AvailableRailOption> {
    #[cfg(not(feature = "scruple"))]
    {
        let _ = (spec, target);
        None
    }
    #[cfg(feature = "scruple")]
    {
        let required = target.expected_grains();
        if required == 0 {
            return None;
        }
        // Recipient must accept Scruple eCash (explicit federations or SQIsign lock key).
        let recipient_accepts = !target.recipient_scruple_federations.is_empty()
            || target.recipient_scruple_lock_pubkey.is_some();
        if !recipient_accepts {
            return None;
        }

        let store = SCRUPLE_WALLET.resolve();
        let status = store.status().read().clone();
        if status != ScrupleWalletStatus::Ready {
            return Some(AvailableRailOption {
                rail_id: spec.id.to_string(),
                label: spec.label.to_string(),
                short_label: spec.short_label.to_string(),
                readiness: RailReadiness::NeedsSetup {
                    action_label: "Open Scruple".to_string(),
                    subtitle: "Initialize your Scruple wallet at /scruplewallet first.".to_string(),
                },
                selected_mint: None,
            });
        }

        let feds = store.federations().read().clone();
        let matching_fed = if target.recipient_scruple_federations.is_empty() {
            feds.iter().max_by_key(|f| f.unspent_grains).cloned()
        } else {
            feds.iter()
                .filter(|f| {
                    target
                        .recipient_scruple_federations
                        .iter()
                        .any(|(fid, _)| fid.eq_ignore_ascii_case(&f.federation_id))
                })
                .max_by_key(|f| f.unspent_grains)
                .cloned()
        };

        let Some(best) = matching_fed else {
            return Some(AvailableRailOption {
                rail_id: spec.id.to_string(),
                label: spec.label.to_string(),
                short_label: spec.short_label.to_string(),
                readiness: RailReadiness::Incompatible {
                    reason: "No shared Scruple federation joined with this recipient.".to_string(),
                },
                selected_mint: None,
            });
        };

        let total_needed = required.saturating_add(best.swap_fee_grains);
        let readiness = if required <= best.swap_fee_grains {
            RailReadiness::Incompatible {
                reason: format!(
                    "Amount ({}) must exceed federation swap fee ({}).",
                    format_scruple_auto(required),
                    format_scruple_auto(best.swap_fee_grains)
                ),
            }
        } else if best.unspent_grains >= total_needed {
            RailReadiness::Ready {
                balance: Some(AssetAmount::grains(best.unspent_grains)),
                subtitle: format!(
                    "Instant SIP-0002 eCash · swap fee {}",
                    format_scruple_auto(best.swap_fee_grains)
                ),
            }
        } else {
            RailReadiness::InsufficientBalance {
                balance: AssetAmount::grains(best.unspent_grains),
                required: AssetAmount::grains(total_needed),
                subtitle: format!(
                    "Need {} (incl. fee), have {} in matching federation",
                    format_scruple_auto(total_needed),
                    format_scruple_auto(best.unspent_grains)
                ),
            }
        };

        Some(AvailableRailOption {
            rail_id: spec.id.to_string(),
            label: spec.label.to_string(),
            short_label: spec.short_label.to_string(),
            readiness,
            selected_mint: Some(best.federation_id),
        })
    }
}

pub async fn pay(
    target: &PaymentTarget,
    selected_federation: Option<&str>,
) -> CoordinatorPayOutcome {
    #[cfg(not(feature = "scruple"))]
    {
        let _ = (target, selected_federation);
        CoordinatorPayOutcome::Failed {
            rail_id: rail_ids::SCRUPLE_ECASH.to_string(),
            before_publish: true,
            reason: "Scruple eCash wallet is not enabled in this build.".to_string(),
        }
    }
    #[cfg(feature = "scruple")]
    {
        let grains = target.expected_grains();
        if grains == 0 {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_ids::SCRUPLE_ECASH.to_string(),
                before_publish: true,
                reason: "Scruple payment amount must be greater than 0 grains.".to_string(),
            };
        }
        if !scruple::is_wallet_ready() {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_ids::SCRUPLE_ECASH.to_string(),
                before_publish: true,
                reason: "Scruple wallet is not initialized yet.".to_string(),
            };
        }

        // Fail closed if recipient publishes no Scruple eCash routing metadata at all.
        if target.recipient_scruple_federations.is_empty()
            && target.recipient_scruple_lock_pubkey.is_none()
        {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_ids::SCRUPLE_ECASH.to_string(),
                before_publish: true,
                reason: "Recipient has no Scruple eCash federation or lock pubkey configured."
                    .to_string(),
            };
        }

        // Validate explicit federation selection against recipient's accepted federations.
        let chosen_fed: Option<String> = if let Some(sel) = selected_federation {
            if !target.recipient_scruple_federations.is_empty()
                && !target
                    .recipient_scruple_federations
                    .iter()
                    .any(|(fid, _)| fid.eq_ignore_ascii_case(sel))
            {
                return CoordinatorPayOutcome::Failed {
                    rail_id: rail_ids::SCRUPLE_ECASH.to_string(),
                    before_publish: true,
                    reason: format!(
                        "Selected Scruple federation '{sel}' is not accepted by the recipient."
                    ),
                };
            }
            Some(sel.to_string())
        } else if !target.recipient_scruple_federations.is_empty() {
            let local_feds = scruple::SCRUPLE_WALLET.resolve().federations().peek().clone();
            local_feds
                .iter()
                .filter(|lf| {
                    target
                        .recipient_scruple_federations
                        .iter()
                        .any(|(fid, _)| fid.eq_ignore_ascii_case(&lf.federation_id))
                })
                .max_by_key(|lf| lf.unspent_grains)
                .map(|lf| lf.federation_id.clone())
                .or_else(|| {
                    target
                        .recipient_scruple_federations
                        .first()
                        .map(|(fid, _)| fid.clone())
                })
        } else {
            None
        };
        let explicit_fed = chosen_fed.as_deref();

        let send_res = if let Some(ref lock_hex) = target.recipient_scruple_lock_pubkey {
            match hex::decode(lock_hex.trim())
                .map_err(|e| {
                    nostrblue_protocol::scruple_types::ScrupleError::InvalidArgument(format!(
                        "Invalid recipient SQIsign pubkey: {e}"
                    ))
                })
                .and_then(|bytes| {
                    let arr: [u8; nostrblue_protocol::scruple_types::PK_LEN] = bytes.try_into().map_err(|_| {
                        nostrblue_protocol::scruple_types::ScrupleError::InvalidArgument(
                            "Recipient SQIsign pubkey must be 83 bytes".to_string(),
                        )
                    })?;
                    Ok(arr)
                }) {
                Ok(pk) => {
                    scruple::send_ecash_p2pk_typed(
                        explicit_fed,
                        grains,
                        pk,
                        0,
                        None,
                        "nostr.blue order",
                    )
                    .await
                }
                Err(e) => Err(e),
            }
        } else {
            scruple::send_ecash_bearer_typed(explicit_fed, grains, "nostr.blue order").await
        };

        match send_res {
            Ok(sent) => CoordinatorPayOutcome::Paid {
                rail_id: rail_ids::SCRUPLE_ECASH.to_string(),
                proof_medium: "scruple_ecash".to_string(),
                proof: sent.token,
                reference: Some(sent.fed_id_hex),
                fee: Some(AssetAmount::grains(sent.fee_grains)),
            },
            Err(err) => classify_scruple_send_error(rail_ids::SCRUPLE_ECASH, err),
        }
    }
}

/// Map typed `ScrupleError` onto Payment Coordinator Safety Invariant #3 outcomes:
/// post-WAL transport/timeout/5xx failures MUST yield `CoordinatorPayOutcome::Ambiguous`
/// so callers never auto-retry a potentially committed swap or L1 broadcast.
#[cfg(feature = "scruple")]
pub(crate) fn classify_scruple_send_error(
    rail_id: &str,
    err: nostrblue_protocol::scruple_types::ScrupleError,
) -> CoordinatorPayOutcome {
    match err {
        nostrblue_protocol::scruple_types::ScrupleError::OutcomeAmbiguous { detail, .. } => {
            CoordinatorPayOutcome::Ambiguous {
                rail_id: rail_id.to_string(),
                reason: detail,
            }
        }
        other => CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: other.to_string(),
        },
    }
}

#[cfg(all(test, feature = "scruple"))]
mod tests {
    use super::*;
    use nostrblue_protocol::scruple_types::ScrupleError;

    #[test]
    fn ambiguous_swap_or_broadcast_timeout_maps_to_coordinator_ambiguous() {
        let amb = classify_scruple_send_error(
            rail_ids::SCRUPLE_ECASH,
            ScrupleError::OutcomeAmbiguous {
                detail: "swap timed out after WAL persist".into(),
                recovery_ref: Some("req_123".into()),
            },
        );
        assert!(matches!(
            amb,
            CoordinatorPayOutcome::Ambiguous { rail_id, .. } if rail_id == rail_ids::SCRUPLE_ECASH
        ));

        let pre = classify_scruple_send_error(
            rail_ids::SCRUPLE_ONCHAIN,
            ScrupleError::InsufficientFunds {
                available: 1_000,
                required: 50_000,
            },
        );
        assert!(matches!(
            pre,
            CoordinatorPayOutcome::Failed {
                before_publish: true,
                ..
            }
        ));
    }
}
