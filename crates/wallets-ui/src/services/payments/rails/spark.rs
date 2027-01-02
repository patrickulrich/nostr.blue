//! Self-custodial Spark Bitcoin Lightning payment rail (`rail_ids::SPARK`).
//!
//! Strictly validates every BOLT11 invoice via `validate_bolt11_for_target`,
//! forces `prefer_spark: false` inside `nostrblue-spark::pay_bolt11_verified`
//! so NIP-57 zap preimages and merchant receipts always route cleanly over
//! Lightning, and preserves strict 3-state `Paid` / `Ambiguous` / `Failed`
//! semantics so ambiguous timeouts never trigger double-spends.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use dioxus::prelude::ReadableExt;
use nostrblue_protocol::nip99_commerce::format_int_commas;
use nostrblue_protocol::wallet_keys::{rail_ids, PaymentRailSpec};
use nostrblue_spark::SparkPayOutcome;
use sha2::{Digest, Sha256};

use crate::services::payments::asset::AssetAmount;
use crate::services::payments::coordinator::{
    AvailableRailOption, CoordinatorPayOutcome, PaymentTarget, RailReadiness,
};
use crate::services::payments::rails::lightning::{
    has_lightning_route, validate_bolt11_for_target,
};
use crate::stores::spark::{self, SparkWalletStatus, SparkWalletStoreStoreExt, SPARK_WALLET};

const MAX_TRACKED_INVOICES: usize = 128;

/// Tracks per-invoice attempt counters so retries/duplicates while Paid or Ambiguous
/// reuse the exact same canonical UUID `idempotency_key`, whereas a retry after a
/// definitive post-send `Failed` advances to a fresh UUID so Spark does not replay the
/// stored failed row indefinitely.
static BOLT11_ATTEMPT_NONCE: LazyLock<Mutex<HashMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Clear per-invoice attempt nonces on logout / account switch.
pub fn clear_attempt_cache() {
    BOLT11_ATTEMPT_NONCE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

fn invoice_scope_key(invoice: &str) -> String {
    let normalized = invoice.trim().to_ascii_lowercase();
    let digest = Sha256::digest(normalized.as_bytes());
    hex::encode(digest)
}

fn derive_attempt_uuid(invoice_scope: &str, attempt: u64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"nostrblue-spark-rail-bolt11-v1:");
    hasher.update(invoice_scope.as_bytes());
    hasher.update(b":");
    hasher.update(attempt.to_le_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    // RFC 9562 UUIDv8 with RFC 4122 variant bits for `breez-sdk-spark` `TransferId::from_str`.
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

fn current_idempotency_key_for(invoice: &str) -> (String, String) {
    let scope = invoice_scope_key(invoice);
    let attempt = {
        let map = BOLT11_ATTEMPT_NONCE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.get(&scope).copied().unwrap_or(0)
    };
    let uuid = derive_attempt_uuid(&scope, attempt);
    (scope, uuid)
}

fn advance_attempt_after_failed_send(invoice_scope: &str) {
    let mut map = BOLT11_ATTEMPT_NONCE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if map.len() >= MAX_TRACKED_INVOICES && !map.contains_key(invoice_scope) {
        map.clear();
    }
    let entry = map.entry(invoice_scope.to_string()).or_insert(0);
    *entry = entry.saturating_add(1);
}

fn valid_hex_preimage(raw: Option<String>) -> Option<String> {
    raw.map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| p.len() == 64 && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Evaluate readiness of the Spark Bitcoin Lightning rail for `target`.
pub fn evaluate_spark(
    spec: &PaymentRailSpec,
    target: &PaymentTarget,
) -> Option<AvailableRailOption> {
    if !has_lightning_route(target) {
        return None;
    }

    let store = SPARK_WALLET.resolve();
    let status = store.status().read().clone();
    let balance_sats = *store.balance_sats().read();

    let readiness = if !spark::has_effective_api_key() {
        RailReadiness::NeedsSetup {
            action_label: "API Key".to_string(),
            subtitle: "Add a Breez API key in /wallet → Bitcoin → Spark Settings".to_string(),
        }
    } else if !spark::has_active_spark_key() {
        RailReadiness::NeedsSetup {
            action_label: "Set Up Spark".to_string(),
            subtitle: "Create a 24-word Funding Key or import a key in /wallet".to_string(),
        }
    } else if !spark::check_terms_accepted() {
        RailReadiness::NeedsSetup {
            action_label: "Open Spark".to_string(),
            subtitle: "Accept wallet terms in /wallet to activate".to_string(),
        }
    } else {
        match status {
            SparkWalletStatus::Ready => {
                if balance_sats < target.amount_sats {
                    RailReadiness::InsufficientBalance {
                        balance: AssetAmount::sats(balance_sats),
                        required: AssetAmount::sats(target.amount_sats),
                        subtitle: format!("Spark balance: {} sats", format_int_commas(balance_sats)),
                    }
                } else {
                    RailReadiness::Ready {
                        balance: Some(AssetAmount::sats(balance_sats)),
                        subtitle: "Instant self-custodial Spark Lightning payment".to_string(),
                    }
                }
            }
            SparkWalletStatus::Loading => RailReadiness::NeedsSetup {
                action_label: "Syncing…".to_string(),
                subtitle: "Spark wallet is syncing…".to_string(),
            },
            SparkWalletStatus::Error(err) => RailReadiness::NeedsSetup {
                action_label: "Reconnect".to_string(),
                subtitle: err,
            },
            SparkWalletStatus::NeedsKey => RailReadiness::NeedsSetup {
                action_label: "Set Up Spark".to_string(),
                subtitle: "Configure your recovery phrase in /wallet".to_string(),
            },
            SparkWalletStatus::NeedsApiKey => RailReadiness::NeedsSetup {
                action_label: "API Key".to_string(),
                subtitle: "Configure a Breez API key in /wallet → Bitcoin → Spark Settings".to_string(),
            },
            SparkWalletStatus::Uninitialized => RailReadiness::Ready {
                balance: None,
                subtitle: "Self-custodial Spark Lightning (connects automatically)".to_string(),
            },
        }
    };

    Some(AvailableRailOption {
        rail_id: spec.id.to_string(),
        label: spec.label.to_string(),
        short_label: spec.short_label.to_string(),
        readiness,
        selected_mint: None,
    })
}

/// Execute a verified BOLT11 payment via Spark Lightning.
///
/// Lazily initializes the Spark engine if the active account already has a key,
/// API key, and accepted terms. Never auto-retries on `Ambiguous`.
pub async fn pay_spark(target: &PaymentTarget) -> CoordinatorPayOutcome {
    let rail_id = rail_ids::SPARK;
    let Some(invoice) = target.bolt11.as_deref() else {
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: "No Lightning invoice available for Spark payment.".to_string(),
        };
    };
    if let Err(err) = validate_bolt11_for_target(invoice, target) {
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: err,
        };
    }

    if !spark::is_wallet_ready() {
        if !spark::has_effective_api_key() {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: "Spark API key is not configured.".to_string(),
            };
        }
        if !spark::has_active_spark_key() {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: "Spark wallet key is not configured. Open /wallet first.".to_string(),
            };
        }
        if !spark::check_terms_accepted() {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: "Accept Spark wallet terms in /wallet first.".to_string(),
            };
        }
        if let Err(e) = spark::init_wallet().await {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: format!("Could not connect Spark wallet: {e}"),
            };
        }
    }

    let (invoice_scope, idem_key) = current_idempotency_key_for(invoice);

    match spark::pay_bolt11_verified(invoice, None, Some(idem_key)).await {
        SparkPayOutcome::Paid {
            payment_id,
            preimage,
            fee_sats,
        } => {
            let mut resolved_preimage = valid_hex_preimage(preimage);
            let mut resolved_fee = fee_sats;
            if resolved_preimage.is_none()
                && !payment_id.is_empty()
                && let Ok(Some(row)) = spark::get_payment(&payment_id).await
            {
                resolved_preimage = valid_hex_preimage(row.preimage);
                if resolved_fee == 0 {
                    resolved_fee = row.fees_sats;
                }
            }
            CoordinatorPayOutcome::Paid {
                rail_id: rail_id.to_string(),
                proof_medium: "lightning".to_string(),
                proof: resolved_preimage.unwrap_or_else(|| "manual_payment".to_string()),
                reference: (!payment_id.is_empty()).then_some(payment_id),
                fee: Some(AssetAmount::sats(resolved_fee)),
            }
        }
        SparkPayOutcome::Ambiguous { reason, .. } => CoordinatorPayOutcome::Ambiguous {
            rail_id: rail_id.to_string(),
            reason,
        },
        SparkPayOutcome::Failed {
            before_send,
            reason,
        } => {
            if !before_send {
                advance_attempt_after_failed_send(&invoice_scope);
            }
            CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: before_send,
                reason,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bolt11_attempt_idempotency_key_is_canonical_and_stable_until_post_send_failure() {
        clear_attempt_cache();
        let inv_a = "LNBC100N1P0TESTINVOICEA";
        let inv_b = "lnbc100n1p0testinvoiceb";

        let (scope_a, k1) = current_idempotency_key_for(inv_a);
        let parsed = uuid::Uuid::parse_str(&k1).expect("canonical UUID");
        assert_eq!(parsed.get_version_num(), 8);
        assert_eq!(parsed.get_variant(), uuid::Variant::RFC4122);

        // Case/whitespace-insensitive stability across duplicate/ambiguous calls.
        let (_, k2) = current_idempotency_key_for("  lnbc100n1p0testinvoicea  ");
        assert_eq!(k1, k2);

        // Distinct invoices produce distinct UUIDs.
        let (_, kb) = current_idempotency_key_for(inv_b);
        assert_ne!(k1, kb);

        // Advancing after a definitive post-send failure yields a fresh canonical UUID.
        advance_attempt_after_failed_send(&scope_a);
        let (_, k3) = current_idempotency_key_for(inv_a);
        assert_ne!(k1, k3);
        assert!(uuid::Uuid::parse_str(&k3).is_ok());

        clear_attempt_cache();
    }
}
