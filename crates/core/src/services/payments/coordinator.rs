//! Shared Multi-Asset, Multi-Rail Payment Coordinator types & runtime port.
//!
//! Defines the asset-neutral data structures (`PaymentTarget`, `RailReadiness`,
//! `AvailableRailOption`, `CoordinatorPayOutcome`) and delegates execution to a
//! runtime-registered [`PaymentCoordinatorBackend`] (wired once at startup from
//! the payment rails layer / `crates/wallets-ui`).
//!
//! This allows `nostrblue-shared-ui` (`LightningInvoicePanel`) and vertical
//! crates (`shop`, `ai-chat`, `mostro-ui`, `audio`) to evaluate & execute
//! payments without statically importing any wallet crate.

use std::sync::{Arc, LazyLock, Mutex};

use nostrblue_protocol::wallet_keys::rail_ids;

use crate::lifecycle::LocalBoxFuture;
use crate::services::payments::asset::{AssetAmount, PaymentAsset};
use crate::utils::nips::nipa3::PayToTarget;

/// Description of the target being paid.
#[derive(Clone, Debug, Default)]
pub struct PaymentTarget {
    /// Settlement asset for this payment (`BtcSats` by default).
    pub asset: PaymentAsset,
    /// Expected amount in satoshis (when `asset == PaymentAsset::BtcSats`).
    pub amount_sats: u64,
    /// Expected amount in Scruple grains (when `asset == PaymentAsset::ScrupleGrains`).
    pub amount_grains: Option<u64>,
    /// Expected amount in Bitcoin Cash satoshis (when `asset == PaymentAsset::BchSats`).
    pub amount_bch_sats: Option<u64>,
    /// Optional pre-generated BOLT11 Lightning invoice.
    pub bolt11: Option<String>,
    /// Optional recipient hex pubkey (for P2PK Cashu lock / Scruple tip context / NIP-A3 lookup).
    pub recipient_pubkey: Option<String>,
    /// Optional recipient Lightning address (`lud16`).
    pub recipient_lud16: Option<String>,
    /// Recipient-accepted Cashu mint URLs (e.g. from kind 10019).
    pub recipient_cashu_mints: Vec<String>,
    /// Recipient Cashu P2PK receiving pubkey (from kind 10019, falls back to `recipient_pubkey`).
    pub recipient_cashu_p2pk: Option<String>,
    /// Recipient-accepted Scruple federations `(federation_id_hex, gateway_url)`.
    pub recipient_scruple_federations: Vec<(String, String)>,
    /// Recipient Scruple SQIsign lock pubkey (`166`-hex from `kind:10022`).
    pub recipient_scruple_lock_pubkey: Option<String>,
    /// Recipient Scruple L1 Bech32m address (`xsl1p...` / `xsl1z...`).
    pub recipient_scruple_l1_address: Option<String>,
    /// Recipient Bitcoin Cash CashAddr (`bitcoincash:q...`).
    pub recipient_bch_address: Option<String>,
    /// Recipient NIP-A3 `payto` targets.
    pub recipient_payto: Vec<PayToTarget>,
    /// Whether "Pay Later / Request Invoice" is permitted for this flow.
    pub allow_pay_later: bool,
    /// Optional permitted BOLT-11 networks (e.g. Signet/Testnet/Regtest for non-mainnet Mostro daemons).
    /// When `None`, defaults to Bitcoin mainnet.
    pub allowed_currencies: Option<Vec<lightning_invoice::Currency>>,
}

impl PaymentTarget {
    /// Expected Scruple grains when `asset == PaymentAsset::ScrupleGrains`.
    pub fn expected_grains(&self) -> u64 {
        self.amount_grains.unwrap_or(0)
    }

    /// Expected Bitcoin Cash satoshis when `asset == PaymentAsset::BchSats`.
    pub fn expected_bch_sats(&self) -> u64 {
        self.amount_bch_sats.unwrap_or(0)
    }
}

/// Real-time readiness status for one enabled payment rail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RailReadiness {
    /// Ready to execute right now.
    Ready {
        balance: Option<AssetAmount>,
        subtitle: String,
    },
    /// User's balance on this rail is below the required amount.
    InsufficientBalance {
        balance: AssetAmount,
        required: AssetAmount,
        subtitle: String,
    },
    /// Rail is enabled by user, but requires connection or funding first.
    NeedsSetup {
        action_label: String,
        subtitle: String,
    },
    /// Rail cannot settle this specific recipient/target.
    Incompatible { reason: String },
}

impl RailReadiness {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }
}

/// One selectable wallet option rendered in `WalletRailPicker` / `LightningInvoicePanel`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvailableRailOption {
    pub rail_id: String,
    pub label: String,
    pub short_label: String,
    pub readiness: RailReadiness,
    /// Optional chosen mint URL (Cashu) or federation ID (Scruple eCash).
    pub selected_mint: Option<String>,
}

/// Outcome of executing a payment through the payment coordinator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoordinatorPayOutcome {
    Paid {
        rail_id: String,
        /// Proof medium string for Kind-16/17 (`"lightning"`, `"cashu"`, `"scruple_ecash"`, `"scruple"`, `"bitcoin"`, `"payto"`).
        proof_medium: String,
        /// Proof string (64-hex preimage, `cashu...` token, `scashA...` token, L1 txid, or `"manual_payment"`).
        proof: String,
        /// Optional rail-specific payment reference (e.g. mint URL, federation ID, or L1 address).
        reference: Option<String>,
        fee: Option<AssetAmount>,
    },
    /// Payment may be in-flight (e.g. NWC timeout after publish).
    /// Callers MUST NOT auto-retry or fall back to another wallet!
    Ambiguous { rail_id: String, reason: String },
    /// Definitive non-payment — safe for user to pick another rail or retry.
    Failed {
        rail_id: String,
        before_publish: bool,
        reason: String,
    },
}

/// Pre-quoted Cashu → Lightning melt preview (amount + mint fee reserve).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CashuMeltPreview {
    pub mint_url: String,
    pub quote_id: String,
    pub amount_sats: u64,
    pub fee_reserve_sats: u64,
}

/// Runtime backend registered by the payments/wallets layer to evaluate and
/// execute multi-rail payments.
pub trait PaymentCoordinatorBackend: Send + Sync {
    fn evaluate_available_rails(&self, target: &PaymentTarget) -> Vec<AvailableRailOption>;
    fn pay_via_rail(
        &self,
        rail_id: String,
        target: PaymentTarget,
        selected_mint: Option<String>,
    ) -> LocalBoxFuture<'static, CoordinatorPayOutcome>;
    fn spark_instant_ready(&self, _min_sats: u64, _reactive: bool) -> bool {
        false
    }
    fn cashu_lightning_ready(&self, _min_sats: u64) -> bool {
        false
    }
    fn preview_cashu_melt(
        &self,
        _mint_url: String,
        _bolt11: String,
    ) -> LocalBoxFuture<'static, Result<CashuMeltPreview, String>> {
        Box::pin(async { Err("Cashu wallet is not enabled.".to_string()) })
    }
    fn pay_lightning_melt_with_preview(
        &self,
        _target: PaymentTarget,
        _preview: CashuMeltPreview,
    ) -> LocalBoxFuture<'static, CoordinatorPayOutcome> {
        Box::pin(async {
            CoordinatorPayOutcome::Failed {
                rail_id: rail_ids::CASHU_LIGHTNING.to_string(),
                before_publish: true,
                reason: "Cashu wallet is not enabled.".to_string(),
            }
        })
    }
}

static PAYMENT_COORDINATOR_BACKEND: LazyLock<Mutex<Option<Arc<dyn PaymentCoordinatorBackend>>>> =
    LazyLock::new(|| Mutex::new(None));

/// Register the runtime payment coordinator backend (called once at startup).
pub fn register_payment_coordinator_backend(backend: Arc<dyn PaymentCoordinatorBackend>) {
    *PAYMENT_COORDINATOR_BACKEND
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(backend);
}

/// Evaluate ALL user-enabled payment rails compatible with `target.asset` and
/// recipient routes, returning every selectable option in priority order.
pub fn evaluate_available_rails(target: &PaymentTarget) -> Vec<AvailableRailOption> {
    let backend = PAYMENT_COORDINATOR_BACKEND
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match backend {
        Some(b) => b.evaluate_available_rails(target),
        None => Vec::new(),
    }
}

/// Choose the default initially-highlighted rail ID from evaluated options.
pub fn default_selected_rail(options: &[AvailableRailOption]) -> Option<String> {
    options
        .iter()
        .find(|o| o.readiness.is_ready() && o.rail_id != rail_ids::PAY_LATER)
        .or_else(|| options.iter().find(|o| o.readiness.is_ready()))
        .or_else(|| options.first())
        .map(|o| o.rail_id.clone())
}

/// Execute an instant electronic payment over `rail_id` via the registered backend.
pub async fn pay_via_rail(
    rail_id: &str,
    target: &PaymentTarget,
    selected_mint: Option<&str>,
) -> CoordinatorPayOutcome {
    if crate::stores::privacy_lock::is_scope_locked_sync(
        crate::stores::privacy_lock::LockScope::Wallet,
    ) {
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: "Wallet is locked. Unlock Privacy Lock to authorize payments.".to_string(),
        };
    }
    let backend = PAYMENT_COORDINATOR_BACKEND
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match backend {
        Some(b) => {
            b.pay_via_rail(
                rail_id.to_string(),
                target.clone(),
                selected_mint.map(str::to_string),
            )
            .await
        }
        None => CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: "Payment coordinator backend is not initialized.".to_string(),
        },
    }
}

/// Check whether the self-custodial Spark Lightning rail is enabled & ready to
/// pay at least `min_sats` (reactive when called during render).
pub fn spark_instant_ready(min_sats: u64, reactive: bool) -> bool {
    let backend = PAYMENT_COORDINATOR_BACKEND
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    backend.is_some_and(|b| b.spark_instant_ready(min_sats, reactive))
}

/// Check whether Cashu → Lightning melt has at least `min_sats` ready to pay.
pub fn cashu_lightning_ready(min_sats: u64) -> bool {
    let backend = PAYMENT_COORDINATOR_BACKEND
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    backend.is_some_and(|b| b.cashu_lightning_ready(min_sats))
}

/// Request a Cashu → Lightning melt quote preview (`fee_reserve_sats`) via the backend.
pub async fn preview_cashu_melt(
    mint_url: &str,
    bolt11: &str,
) -> Result<CashuMeltPreview, String> {
    let backend = PAYMENT_COORDINATOR_BACKEND
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match backend {
        Some(b) => b.preview_cashu_melt(mint_url.to_string(), bolt11.to_string()).await,
        None => Err("Payment coordinator backend is not initialized.".to_string()),
    }
}

/// Execute a Cashu → Lightning melt using a pre-quoted [`CashuMeltPreview`].
pub async fn pay_lightning_melt_with_preview(
    target: &PaymentTarget,
    preview: &CashuMeltPreview,
) -> CoordinatorPayOutcome {
    if crate::stores::privacy_lock::is_scope_locked_sync(
        crate::stores::privacy_lock::LockScope::Wallet,
    ) {
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_ids::CASHU_LIGHTNING.to_string(),
            before_publish: true,
            reason: "Wallet is locked. Unlock Privacy Lock to authorize payments.".to_string(),
        };
    }
    let backend = PAYMENT_COORDINATOR_BACKEND
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match backend {
        Some(b) => b.pay_lightning_melt_with_preview(target.clone(), preview.clone()).await,
        None => CoordinatorPayOutcome::Failed {
            rail_id: rail_ids::CASHU_LIGHTNING.to_string(),
            before_publish: true,
            reason: "Payment coordinator backend is not initialized.".to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::privacy_lock::{
        install_test_engine, PrivacyLockConfig, TEST_ENGINE_LOCK,
    };

    #[test]
    fn pay_via_rail_fails_closed_when_wallet_scope_is_locked() {
        let _lock = TEST_ENGINE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = install_test_engine(
            PrivacyLockConfig {
                enabled: true,
                lock_wallet: true,
                ..PrivacyLockConfig::default()
            },
            "4321",
        );

        let target = PaymentTarget {
            amount_sats: 21,
            bolt11: Some("lnbc210n1test".to_string()),
            ..Default::default()
        };
        let outcome = futures::executor::block_on(pay_via_rail(rail_ids::NWC, &target, None));
        match outcome {
            CoordinatorPayOutcome::Failed {
                rail_id,
                before_publish,
                reason,
            } => {
                assert_eq!(rail_id, rail_ids::NWC);
                assert!(before_publish, "locked wallet must fail closed before publish");
                assert!(
                    reason.contains("Wallet is locked"),
                    "unexpected error reason: {reason}"
                );
            }
            other => panic!("expected Failed when Wallet scope is locked, got {other:?}"),
        }
    }
}
