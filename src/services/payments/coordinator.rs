#![cfg_attr(not(any(feature = "marketplace", feature = "mostro")), allow(dead_code))]
//! Unified Multi-Asset, Multi-Rail Wallet Payment Coordinator.
//!
//! Thin orchestrator delegating per-rail evaluation and execution to
//! [`crate::services::payments::rails`]. Powers Marketplace Checkout,
//! Pay-Later Order Settlement, Mostro Hold Invoices, and Zaps across
//! every wallet rail a user has enabled in `/settings/payments`:
//! - Direct Cashu ecash & P2PK (NUT-11/60/61) when Cashu is enabled & merchant accepts ecash
//! - Cashu → Lightning melt (with explicit mint fee reserve preview)
//! - Self-custodial Spark Bitcoin Lightning (`spark`)
//! - Nostr Wallet Connect (NIP-47 `pay_invoice_verified` with `Ambiguous` safety)
//! - WebLN browser extension (`pay_webln_preimage`)
//! - Bring Your Own Lightning (QR / Copy BOLT11 / optional `lightning:` URI handoff)
//! - Scruple SIP-0002 eCash (`scruple_ecash`) & On-Chain L1 (`scruple_onchain`)
//! - Multi-asset NIP-A3 `payto` targets
//! - Pay Later / Request Invoice (Kind-16 Type-1 order)

use crate::services::payments::asset::{AssetAmount, PaymentAsset};
use crate::services::payments::rails;
use crate::stores::settings_store;
use crate::utils::nips::nipa3::PayToTarget;
use dioxus::prelude::ReadableExt;
use nostrblue_protocol::wallet_keys::{find_rail_spec, rail_ids};

#[cfg(feature = "cashu")]
#[allow(unused_imports)]
pub use crate::services::payments::rails::cashu::{
    pay_lightning_melt_with_preview, pick_cashu_mint, preview_cashu_melt,
    total_cashu_balance_sats, CashuMeltPreview,
};

/// Description of the target being paid.
#[derive(Clone, Debug, Default)]
pub struct PaymentTarget {
    /// Settlement asset for this payment (`BtcSats` by default).
    pub asset: PaymentAsset,
    /// Expected amount in satoshis (when `asset == PaymentAsset::BtcSats`).
    pub amount_sats: u64,
    /// Expected amount in Scruple grains (when `asset == PaymentAsset::ScrupleGrains`).
    #[allow(dead_code)]
    pub amount_grains: Option<u64>,
    /// Expected amount in Bitcoin Cash satoshis (when `asset == PaymentAsset::BchSats`).
    #[allow(dead_code)]
    pub amount_bch_sats: Option<u64>,
    /// Optional pre-generated BOLT11 Lightning invoice.
    pub bolt11: Option<String>,
    /// Optional recipient hex pubkey (for P2PK Cashu lock / Scruple tip context / NIP-A3 lookup).
    #[cfg_attr(not(feature = "cashu"), allow(dead_code))]
    pub recipient_pubkey: Option<String>,
    /// Optional recipient Lightning address (`lud16`).
    pub recipient_lud16: Option<String>,
    /// Recipient-accepted Cashu mint URLs (e.g. from kind 10019).
    #[cfg_attr(not(feature = "cashu"), allow(dead_code))]
    pub recipient_cashu_mints: Vec<String>,
    /// Recipient Cashu P2PK receiving pubkey (from kind 10019, falls back to `recipient_pubkey`).
    #[cfg_attr(not(feature = "cashu"), allow(dead_code))]
    pub recipient_cashu_p2pk: Option<String>,
    /// Recipient-accepted Scruple federations `(federation_id_hex, gateway_url)`.
    #[allow(dead_code)]
    pub recipient_scruple_federations: Vec<(String, String)>,
    /// Recipient Scruple SQIsign lock pubkey (`166`-hex from `kind:10022`).
    #[allow(dead_code)]
    pub recipient_scruple_lock_pubkey: Option<String>,
    /// Recipient Scruple L1 Bech32m address (`xsl1p...` / `xsl1z...`).
    #[allow(dead_code)]
    pub recipient_scruple_l1_address: Option<String>,
    /// Recipient Bitcoin Cash CashAddr (`bitcoincash:q...`).
    #[allow(dead_code)]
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
    #[allow(dead_code)]
    pub fn expected_grains(&self) -> u64 {
        self.amount_grains.unwrap_or(0)
    }

    /// Expected Bitcoin Cash satoshis when `asset == PaymentAsset::BchSats`.
    #[allow(dead_code)]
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
        #[allow(dead_code)]
        balance: AssetAmount,
        #[allow(dead_code)]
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

/// One selectable wallet option rendered in `WalletRailPicker`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvailableRailOption {
    pub rail_id: String,
    pub label: String,
    pub short_label: String,
    pub readiness: RailReadiness,
    /// Optional chosen mint URL (Cashu) or federation ID (Scruple eCash).
    pub selected_mint: Option<String>,
}

/// Outcome of executing a payment through `WalletPaymentCoordinator`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoordinatorPayOutcome {
    Paid {
        rail_id: String,
        /// Proof medium string for Kind-16/17 (`"lightning"`, `"cashu"`, `"scruple_ecash"`, `"scruple"`, `"bitcoin"`, `"payto"`).
        proof_medium: String,
        /// Proof string (64-hex preimage, `cashu...` token, `scashA...` token, L1 txid, or `"manual_payment"`).
        proof: String,
        /// Optional rail-specific payment reference (e.g. mint URL, federation ID, or L1 address).
        #[allow(dead_code)]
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

/// Evaluate ALL user-enabled payment rails compatible with `target.asset` and
/// recipient routes, returning every selectable option in priority order.
pub fn evaluate_available_rails(target: &PaymentTarget) -> Vec<AvailableRailOption> {
    let settings = settings_store::SETTINGS.read().clone();
    let ordered_ids = settings.payments.effective_ordered_rails(&settings);
    let mut options = Vec::new();

    for id in ordered_ids {
        let Some(spec) = find_rail_spec(&id) else {
            continue;
        };
        let evaluated = match (target.asset, id.as_str()) {
            #[cfg(feature = "cashu")]
            (PaymentAsset::BtcSats, rail_ids::CASHU_DIRECT) => {
                rails::cashu::evaluate_direct(spec, target)
            }
            #[cfg(feature = "cashu")]
            (PaymentAsset::BtcSats, rail_ids::CASHU_LIGHTNING) => {
                rails::cashu::evaluate_lightning_melt(spec, target)
            }
            #[cfg(feature = "spark")]
            (PaymentAsset::BtcSats, rail_ids::SPARK) => rails::spark::evaluate_spark(spec, target),
            (PaymentAsset::BtcSats, rail_ids::NWC) => rails::lightning::evaluate_nwc(spec, target),
            (PaymentAsset::BtcSats, rail_ids::WEBLN) => {
                rails::lightning::evaluate_webln(spec, target)
            }
            (PaymentAsset::BtcSats, rail_ids::EXTERNAL_QR) => {
                rails::lightning::evaluate_external_qr(spec, target)
            }
            (PaymentAsset::ScrupleGrains, rail_ids::SCRUPLE_ECASH) => {
                rails::scruple_ecash::evaluate(spec, target)
            }
            (PaymentAsset::ScrupleGrains, rail_ids::SCRUPLE_ONCHAIN) => {
                rails::scruple_onchain::evaluate(spec, target)
            }
            (PaymentAsset::BchSats, rail_ids::BCH_ONCHAIN) => {
                rails::bch_onchain::evaluate(spec, target)
            }
            (_, rail_ids::NIP_A3_PAYTO) => rails::payto::evaluate(spec, target),
            _ => None,
        };
        if let Some(opt) = evaluated {
            options.push(opt);
        }
    }

    if target.allow_pay_later {
        options.push(rails::pay_later::build_option());
    }

    options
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

/// Execute an instant electronic payment over `rail_id`.
///
/// Validates BOLT11 invoices strictly against `expected_sats` before sending.
/// Never auto-retries on `CoordinatorPayOutcome::Ambiguous`.
pub async fn pay_via_rail(
    rail_id: &str,
    target: &PaymentTarget,
    selected_mint: Option<&str>,
) -> CoordinatorPayOutcome {
    use nostrblue_protocol::wallet_keys::PaymentAssetKind;
    // Enforce asset match between selected rail and target asset so a BTC rail
    // can never be dispatched for a Scruple target (or vice versa).
    if let Some(spec) = find_rail_spec(rail_id) {
        let asset_matches = matches!(
            (spec.asset, target.asset),
            (PaymentAssetKind::BtcSats, PaymentAsset::BtcSats)
                | (PaymentAssetKind::ScrupleGrains, PaymentAsset::ScrupleGrains)
                | (PaymentAssetKind::BchSats, PaymentAsset::BchSats)
                | (PaymentAssetKind::MultiAsset, _)
        );
        if !asset_matches {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: format!(
                    "Payment rail '{rail_id}' does not support target asset {:?}.",
                    target.asset
                ),
            };
        }
    }
    // Reject zero-amount payments upfront so no rail ever executes an unverified
    // amountless invoice without explicit opt-in.
    match target.asset {
        PaymentAsset::BtcSats if target.amount_sats == 0 => {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: "Refusing to execute zero-sat payment.".to_string(),
            };
        }
        PaymentAsset::ScrupleGrains if target.expected_grains() == 0 => {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: "Refusing to execute zero-grain Scruple payment.".to_string(),
            };
        }
        PaymentAsset::BchSats if target.expected_bch_sats() == 0 => {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: "Refusing to execute zero-sat Bitcoin Cash payment.".to_string(),
            };
        }
        _ => {}
    }
    match rail_id {
        #[cfg(feature = "spark")]
        rail_ids::SPARK => rails::spark::pay_spark(target).await,
        rail_ids::NWC => rails::lightning::pay_nwc(target).await,
        rail_ids::WEBLN => rails::lightning::pay_webln(target).await,
        #[cfg(feature = "cashu")]
        rail_ids::CASHU_DIRECT => rails::cashu::pay_direct(target, selected_mint).await,
        #[cfg(feature = "cashu")]
        rail_ids::CASHU_LIGHTNING => {
            rails::cashu::pay_lightning_melt(target, selected_mint).await
        }
        rail_ids::SCRUPLE_ECASH => rails::scruple_ecash::pay(target, selected_mint).await,
        rail_ids::SCRUPLE_ONCHAIN => rails::scruple_onchain::pay(target).await,
        rail_ids::BCH_ONCHAIN => rails::bch_onchain::pay(target).await,
        other => CoordinatorPayOutcome::Failed {
            rail_id: other.to_string(),
            before_publish: true,
            reason: format!("Rail '{other}' requires interactive confirmation."),
        },
    }
}
