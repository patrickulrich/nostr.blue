//! SDK-free models exposed by `nostrblue-spark` to `nostr.blue`'s stores,
//! payment coordinator, and `/sparkwallet` UI.

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// Default automatic on-chain deposit claim ceiling (sat/vB).
/// High enough to avoid stalling during normal Bitcoin mempool activity while
/// still capping severe fee spikes.
pub const DEFAULT_AUTO_CLAIM_MAX_SAT_PER_VBYTE: u64 = 10;

/// Default proportional spread cap for automatic deposit claims (1,000 ppm = 0.1%).
pub const DEFAULT_AUTO_CLAIM_PROPORTIONAL_PPM: u32 = 1_000;

/// Default page size for initial Spark snapshots and subsequent "Load more" requests.
pub const SPARK_INITIAL_PAYMENTS_PAGE_SIZE: u32 = 50;

/// Upper bound per single payment page RPC to bound worker IPC payload sizes.
pub const SPARK_MAX_PAYMENTS_PAGE_SIZE: u32 = 200;

/// Spark network selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SparkNetwork {
    #[default]
    Mainnet,
    Regtest,
    Signet,
}

#[cfg(feature = "sdk")]
impl From<SparkNetwork> for breez_sdk_spark::Network {
    fn from(net: SparkNetwork) -> Self {
        match net {
            SparkNetwork::Mainnet => breez_sdk_spark::Network::Mainnet,
            SparkNetwork::Regtest => breez_sdk_spark::Network::Regtest,
            SparkNetwork::Signet => breez_sdk_spark::Network::Signet,
        }
    }
}

/// Optional SOCKS5 proxy configuration (applied on Native targets only; ignored on WASM).
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct SparkProxyConfig {
    pub host: String,
    #[zeroize(skip)]
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl std::fmt::Debug for SparkProxyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SparkProxyConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Configurable maximum fee ceiling for automatic or user-approved Bitcoin L1 deposit claims.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SparkDepositMaxFee {
    /// Fixed maximum total fee in satoshis with no proportional ppm restriction
    /// (used for explicit user-approved manual claims or flat auto-claim caps).
    FixedSats { amount: u64 },
    /// Maximum on-chain fee rate (sat/vB) plus optional proportional spread cap (ppm) and flat sats buffer.
    Rate {
        sat_per_vbyte: u64,
        #[serde(default)]
        proportional_ppm: Option<u32>,
        #[serde(default)]
        fixed_sats: Option<u64>,
    },
    /// Fastest recommended network fee rate plus leeway, with optional proportional/fixed spread cap.
    NetworkRecommended {
        leeway_sat_per_vbyte: u64,
        #[serde(default)]
        proportional_ppm: Option<u32>,
        #[serde(default)]
        fixed_sats: Option<u64>,
    },
    /// Disable automatic deposit claiming (every on-chain deposit requires explicit manual approval).
    Disabled,
}

impl Default for SparkDepositMaxFee {
    fn default() -> Self {
        Self::Rate {
            sat_per_vbyte: DEFAULT_AUTO_CLAIM_MAX_SAT_PER_VBYTE,
            proportional_ppm: Some(DEFAULT_AUTO_CLAIM_PROPORTIONAL_PPM),
            fixed_sats: None,
        }
    }
}

#[cfg(feature = "sdk")]
impl SparkDepositMaxFee {
    /// Convert into `breez_sdk_spark::MaxFee` (`None` disables automatic claiming).
    pub fn into_sdk_max_fee(self) -> Option<breez_sdk_spark::MaxFee> {
        match self {
            Self::FixedSats { amount } => Some(breez_sdk_spark::MaxFee {
                onchain: breez_sdk_spark::MaxOnchainFee::Fixed { amount },
                proportional_ppm: None,
                fixed_sats: None,
            }),
            Self::Rate {
                sat_per_vbyte,
                proportional_ppm,
                fixed_sats,
            } => Some(breez_sdk_spark::MaxFee {
                onchain: breez_sdk_spark::MaxOnchainFee::Rate {
                    sat_per_vbyte: sat_per_vbyte.max(1),
                },
                proportional_ppm,
                fixed_sats,
            }),
            Self::NetworkRecommended {
                leeway_sat_per_vbyte,
                proportional_ppm,
                fixed_sats,
            } => Some(breez_sdk_spark::MaxFee {
                onchain: breez_sdk_spark::MaxOnchainFee::NetworkRecommended {
                    leeway_sat_per_vbyte,
                },
                proportional_ppm,
                fixed_sats,
            }),
            Self::Disabled => None,
        }
    }
}

/// Initialization parameters for connecting [`crate::SparkWalletEngine`].
#[derive(Clone)]
pub struct SparkInitConfig {
    pub mnemonic: Zeroizing<String>,
    pub api_key: Option<Zeroizing<String>>,
    pub network: SparkNetwork,
    pub lnurl_domain: Option<String>,
    pub proxy: Option<SparkProxyConfig>,
    pub private_enabled_default: bool,
    /// Automatic on-chain deposit claim ceiling (`None` uses [`SparkDepositMaxFee::default`]).
    pub max_deposit_claim_fee: Option<SparkDepositMaxFee>,
    /// Explicit opt-in for Breez cloud real-time sync (`false` by default for privacy).
    pub real_time_sync_enabled: bool,
}

impl std::fmt::Debug for SparkInitConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SparkInitConfig")
            .field("mnemonic", &"<redacted>")
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("network", &self.network)
            .field("lnurl_domain", &self.lnurl_domain)
            .field("proxy", &self.proxy)
            .field("private_enabled_default", &self.private_enabled_default)
            .field("max_deposit_claim_fee", &self.max_deposit_claim_fee)
            .field("real_time_sync_enabled", &self.real_time_sync_enabled)
            .finish()
    }
}

/// Payment direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SparkPaymentDirection {
    Send,
    Receive,
}

#[cfg(feature = "sdk")]
impl From<SparkPaymentDirection> for breez_sdk_spark::PaymentType {
    fn from(dir: SparkPaymentDirection) -> Self {
        match dir {
            SparkPaymentDirection::Send => breez_sdk_spark::PaymentType::Send,
            SparkPaymentDirection::Receive => breez_sdk_spark::PaymentType::Receive,
        }
    }
}

/// Explicit 3-state payment status (never collapse `Failed` into `Completed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SparkPaymentStatus {
    Completed,
    Pending,
    Failed,
}

#[cfg(feature = "sdk")]
impl From<SparkPaymentStatus> for breez_sdk_spark::PaymentStatus {
    fn from(status: SparkPaymentStatus) -> Self {
        match status {
            SparkPaymentStatus::Completed => breez_sdk_spark::PaymentStatus::Completed,
            SparkPaymentStatus::Pending => breez_sdk_spark::PaymentStatus::Pending,
            SparkPaymentStatus::Failed => breez_sdk_spark::PaymentStatus::Failed,
        }
    }
}

/// Settlement rail / method of a recorded Spark wallet payment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SparkPaymentKind {
    Lightning,
    Spark,
    Token,
    Deposit,
    Withdraw,
    Unknown,
}

/// UI-ready row for a Spark payment. Non-BTC token rows keep `amount_sats = None`
/// and carry lossless formatted decimal strings in `token_display_amount`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkPaymentRow {
    pub id: String,
    pub direction: SparkPaymentDirection,
    pub status: SparkPaymentStatus,
    pub kind: SparkPaymentKind,
    /// Satoshis for BTC/Lightning/Spark/Deposit/Withdraw rows; ALWAYS `None` for Token rows.
    pub amount_sats: Option<u64>,
    pub fees_sats: u64,
    /// Lossless decimal-scaled amount for Token rows (e.g. `"2.5"`).
    pub token_display_amount: Option<String>,
    pub token_ticker: Option<String>,
    pub token_name: Option<String>,
    pub timestamp: u64,
    pub description: Option<String>,
    pub invoice: Option<String>,
    pub payment_hash: Option<String>,
    pub preimage: Option<String>,
    pub txid: Option<String>,
    pub destination_address: Option<String>,
    pub lightning_address: Option<String>,
    pub is_conversion: bool,
    pub conversion_label: Option<String>,
}

/// Paginated, optionally filtered query for local Spark payment history.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkPaymentsPageQuery {
    pub offset: u32,
    pub limit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction_filter: Option<Vec<SparkPaymentDirection>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_filter: Option<Vec<SparkPaymentStatus>>,
}

/// One page of Spark payments with exact `has_more` flag computed via `limit + 1` probe.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkPaymentsPage {
    pub payments: Vec<SparkPaymentRow>,
    pub has_more: bool,
    pub next_offset: u32,
}

/// Non-BTC Spark token holding projected safely as decimal strings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkTokenHolding {
    pub token_identifier: String,
    pub name: String,
    pub ticker: String,
    pub decimals: u32,
    pub raw_balance_str: String,
    pub formatted_balance: String,
}

/// Registered hosted Lightning Address info (e.g. `alice@breez.tips`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkLightningAddress {
    pub lightning_address: String,
    pub username: String,
    pub description: String,
    pub lnurl_bech32: String,
    pub lnurl_url: String,
}

#[cfg(feature = "sdk")]
impl From<breez_sdk_spark::LightningAddressInfo> for SparkLightningAddress {
    fn from(info: breez_sdk_spark::LightningAddressInfo) -> Self {
        Self {
            lightning_address: info.lightning_address,
            username: info.username,
            description: info.description,
            lnurl_bech32: info.lnurl.bech32,
            lnurl_url: info.lnurl.url,
        }
    }
}

/// Transfer authorization token signed by the current Lightning Address owner
/// so a new wallet key can claim the same username without losing it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkTransferAuth {
    pub username: String,
    pub pubkey: String,
    pub signature: String,
    pub domain: String,
    pub timestamp: u64,
}

#[cfg(feature = "sdk")]
impl From<breez_sdk_spark::TransferAuthorization> for SparkTransferAuth {
    fn from(a: breez_sdk_spark::TransferAuthorization) -> Self {
        Self {
            username: a.username,
            pubkey: a.pubkey,
            signature: a.signature,
            domain: a.domain,
            timestamp: a.timestamp,
        }
    }
}

#[cfg(feature = "sdk")]
impl From<SparkTransferAuth> for breez_sdk_spark::TransferAuthorization {
    fn from(a: SparkTransferAuth) -> Self {
        Self {
            username: a.username,
            pubkey: a.pubkey,
            signature: a.signature,
            domain: a.domain,
            timestamp: a.timestamp,
        }
    }
}

/// Pending / unclaimed on-chain Bitcoin L1 deposit waiting to settle into Spark.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkUnclaimedDeposit {
    pub txid: String,
    pub vout: u32,
    pub amount_sats: u64,
    pub is_mature: bool,
    pub claim_error: Option<String>,
    pub refund_txid: Option<String>,
    pub is_claim_submitted: bool,
    pub is_already_claimed: bool,
}

/// One claim path (early/instant or standard maturity) returned by `fetch_claim_deposit_quote`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkClaimDepositQuoteOption {
    /// Total confirmation depth required for this claim path.
    pub confirmations_required: u32,
    /// Net satoshis credited to Spark after claim fees.
    pub credit_amount_sats: u64,
    /// Claim fee in satoshis (`deposit_amount_sats - credit_amount_sats`).
    pub fee_sats: u64,
    /// Effective auto-claim fee ceiling currently applying to this deposit, if any.
    pub max_fee_sats: Option<u64>,
    /// `true` when derived from current on-chain fee estimates rather than a firm provider quote.
    pub is_estimate: bool,
}

/// Fee quote preview for claiming an unclaimed Bitcoin L1 deposit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkClaimDepositQuote {
    pub txid: String,
    pub vout: u32,
    pub amount_sats: u64,
    pub confirmations: u32,
    /// Early/instant claim option ahead of maturity, when offered by the provider.
    pub instant: Option<SparkClaimDepositQuoteOption>,
    /// Standard claim option once the deposit reaches maturity.
    pub mature: SparkClaimDepositQuoteOption,
}

/// Complete projected wallet snapshot from `SparkWalletEngine`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkWalletSnapshot {
    pub identity_pubkey: String,
    pub balance_sats: u64,
    pub recoverable_funds_sats: u64,
    pub spark_address: Option<String>,
    pub lightning_address: Option<SparkLightningAddress>,
    pub tokens: Vec<SparkTokenHolding>,
    pub payments: Vec<SparkPaymentRow>,
    #[serde(default)]
    pub payments_has_more: bool,
    pub unclaimed_deposits: Vec<SparkUnclaimedDeposit>,
    pub private_mode_enabled: bool,
    pub last_synced_at: Option<u64>,
    pub last_sync_error: Option<String>,
}

/// Strict 3-state outcome of an outgoing Lightning BOLT11 payment.
///
/// Callers MUST NEVER auto-retry or fall back to another rail on `Ambiguous`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SparkPayOutcome {
    /// Confirmed settled on Spark/Lightning.
    Paid {
        payment_id: String,
        preimage: Option<String>,
        fee_sats: u64,
    },
    /// Payment may still be in flight or settled without confirmation.
    /// NEVER retry or fall back to another rail automatically.
    Ambiguous {
        payment_id: Option<String>,
        reason: String,
    },
    /// Definitively failed (either before submission or returned by operators/HTLC).
    Failed { before_send: bool, reason: String },
}

/// On-chain cooperative exit confirmation speed tier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SparkOnchainSpeed {
    Slow,
    #[default]
    Medium,
    Fast,
}

#[cfg(feature = "sdk")]
impl From<SparkOnchainSpeed> for breez_sdk_spark::OnchainConfirmationSpeed {
    fn from(s: SparkOnchainSpeed) -> Self {
        match s {
            SparkOnchainSpeed::Slow => breez_sdk_spark::OnchainConfirmationSpeed::Slow,
            SparkOnchainSpeed::Medium => breez_sdk_spark::OnchainConfirmationSpeed::Medium,
            SparkOnchainSpeed::Fast => breez_sdk_spark::OnchainConfirmationSpeed::Fast,
        }
    }
}

/// Fee preview returned before confirming a send from `/sparkwallet`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkSendPreview {
    /// Short-lived engine cache handle binding `execute_send` to this exact
    /// prepared quote so fees/amounts cannot drift between preview and send.
    #[serde(default)]
    pub quote_id: Option<String>,
    pub kind_label: String,
    pub destination: String,
    pub amount_sats: u64,
    pub fee_sats: u64,
    pub fee_slow_sats: Option<u64>,
    pub fee_medium_sats: Option<u64>,
    pub fee_fast_sats: Option<u64>,
    pub is_spark_zero_fee: bool,
    pub is_onchain: bool,
    pub description: Option<String>,
    pub min_sendable_sats: Option<u64>,
    pub max_sendable_sats: Option<u64>,
}

/// Quote-locked full-drain cooperative exit parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkWithdrawQuote {
    pub destination_address: String,
    pub speed: SparkOnchainSpeed,
    pub gross_sats: u64,
    pub fee_sats: u64,
    pub net_sats: u64,
    pub expires_at: u64,
    pub quote_id: String,
}

/// Outcome of executing a quote-locked L1 cooperative exit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SparkWithdrawOutcome {
    Completed(Box<SparkPaymentRow>),
    /// Leaf optimization or fee market shift changed the fee/net amount; the UI
    /// must display `updated_quote` for explicit user re-confirmation before sending.
    ReconfirmRequired {
        updated_quote: SparkWithdrawQuote,
        reason: String,
    },
}

/// SDK-free classification of a parsed payment input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SparkParsedInput {
    Bolt11 {
        invoice: String,
        amount_sats: Option<u64>,
        description: Option<String>,
    },
    LightningAddress {
        address: String,
        min_sats: u64,
        max_sats: u64,
        comment_allowed: u16,
    },
    LnurlPay {
        domain: String,
        min_sats: u64,
        max_sats: u64,
        comment_allowed: u16,
    },
    LnurlWithdraw {
        default_description: String,
        min_sats: u64,
        max_sats: u64,
    },
    SparkAddress {
        address: String,
    },
    SparkInvoice {
        invoice: String,
        amount_sats: Option<u64>,
        description: Option<String>,
    },
    BitcoinAddress {
        address: String,
        amount_sats: Option<u64>,
    },
    Unsupported(String),
}

/// High-level SDK event summary bridged to reactive Dioxus stores.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SparkEventSummary {
    Synced,
    PaymentSucceeded(SparkPaymentRow),
    PaymentPending(SparkPaymentRow),
    PaymentFailed(SparkPaymentRow),
    PaymentMetadataUpdated(SparkPaymentRow),
    UnclaimedDeposits(Vec<SparkUnclaimedDeposit>),
    ClaimedDeposits(Vec<SparkUnclaimedDeposit>),
    NewDeposits(Vec<SparkUnclaimedDeposit>),
    LightningAddressChanged(Option<SparkLightningAddress>),
    UnilateralExitStateChanged,
    RecoverableFunds(u64),
    AutoOptimization { message: String, running: bool },
}

/// Exported unilateral exit state JSON accompanied by pedigree completeness counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkExitStateExport {
    pub exit_state: String,
    pub total_leaves: usize,
    pub complete_chains: usize,
    pub incomplete_chains: usize,
    pub total_value_sats: u64,
}

/// Result of merging an exported unilateral exit state into the local wallet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkExitStateImportResult {
    pub imported_leaves: u32,
    pub skipped_foreign_leaves: u32,
    pub skipped_conflicting_leaves: u32,
    pub skipped_chains: u32,
}

/// Selection of Spark leaves to include in an emergency fund recovery quote.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SparkRecoverySelection {
    /// Leaves that already left spendable balance (e.g. watchtower/exiting leaves).
    #[default]
    RecoverableOnly,
    /// Every leaf in the wallet, including spendable leaves (emergency exit when operators are unreachable).
    All,
    /// Only the explicitly named leaf IDs.
    Specific { leaf_ids: Vec<String> },
}

#[cfg(feature = "sdk")]
impl From<SparkRecoverySelection> for breez_sdk_spark::ExitLeafSelection {
    fn from(sel: SparkRecoverySelection) -> Self {
        match sel {
            SparkRecoverySelection::RecoverableOnly => {
                breez_sdk_spark::ExitLeafSelection::RecoverableOnly
            }
            SparkRecoverySelection::All => breez_sdk_spark::ExitLeafSelection::All,
            SparkRecoverySelection::Specific { leaf_ids } => {
                breez_sdk_spark::ExitLeafSelection::Specific { leaf_ids }
            }
        }
    }
}

/// Method used to recover an individual Spark leaf on-chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SparkRecoveryMethod {
    Cooperative,
    Unilateral,
}

/// One leaf included in a recovery quote or recovery build.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkRecoveryLeaf {
    pub leaf_id: String,
    pub value_sats: u64,
    pub method: SparkRecoveryMethod,
}

/// One leaf excluded from a recovery quote, with a human-readable reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkSkippedLeaf {
    pub leaf_id: String,
    pub value_sats: u64,
    pub reason: String,
}

/// Prepared fund recovery quote returned by `prepare_recover_funds`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkPrepareRecoverFundsResult {
    pub leaves: Vec<SparkRecoveryLeaf>,
    pub skipped: Vec<SparkSkippedLeaf>,
    pub recoverable_value_sats: u64,
    pub total_fee_sats: u64,
    pub cooperative_fee_sats: u64,
    pub cpfp_fee_sats: u64,
    pub fanout_fee_sats: u64,
    pub refund_fee_sats: u64,
    pub sweep_fee_sats: u64,
    /// `true` when unilateral leaves in this quote require external Bitcoin L1 CPFP funding UTXOs.
    pub requires_external_funding: bool,
    pub funding_single_utxo_sats: Option<u64>,
    pub funding_branches_count: usize,
    pub fee_rate_sat_per_vbyte: u64,
    pub destination: String,
    /// Opaque serialized SDK quote passed verbatim into `recover_funds`.
    pub prepared_json: String,
}

/// Role of an individual signed Bitcoin transaction in a recovery bundle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SparkRecoveryTxKind {
    Cooperative,
    FanOut,
    Node,
    Refund,
    Sweep,
}

/// On-chain broadcast / confirmation status of a recovery transaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SparkExitTxStatus {
    Confirmed { block_height: Option<u32> },
    Ready,
    WaitingForDependencies,
    WaitingForTimelock { spendable_at_height: Option<u32> },
    Unverified,
}

/// One signed Bitcoin transaction in broadcast order returned by `recover_funds`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkRecoveryTransaction {
    pub kind: SparkRecoveryTxKind,
    pub node_id: Option<String>,
    pub txid: String,
    pub tx_hex: String,
    pub cpfp_tx_hex: Option<String>,
    pub csv_timelock_blocks: Option<u32>,
    pub depends_on: Vec<String>,
    pub status: SparkExitTxStatus,
}

/// Cooperative leaf whose watchtower recovery could not be co-signed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkCooperativeRecoveryFailure {
    pub leaf_id: String,
    pub output_txid: String,
    pub output_vout: u32,
    pub error: String,
}

/// Built recovery transactions returned by `recover_funds` (not broadcast automatically).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkRecoverFundsResult {
    pub recoverable_value_sats: u64,
    pub total_fee_sats: u64,
    pub cooperative_fee_sats: u64,
    pub cpfp_fee_sats: u64,
    pub fanout_fee_sats: u64,
    pub refund_fee_sats: u64,
    pub sweep_fee_sats: u64,
    pub leaves: Vec<SparkRecoveryLeaf>,
    pub failed: Vec<SparkCooperativeRecoveryFailure>,
    pub transactions: Vec<SparkRecoveryTransaction>,
    pub fee_rate_sat_per_vbyte: u64,
    pub destination: String,
    /// Opaque serialized SDK recovery bundle passed verbatim into `check_recover_funds`.
    pub recovery_json: String,
}

/// Chain verification verdict for an in-progress recovery bundle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum SparkRecoveryVerdict {
    Valid,
    Done,
    Redo { reason: String },
}

/// Updated recovery bundle and on-chain verdict from `check_recover_funds`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkCheckRecoverFundsResult {
    pub recovery: SparkRecoverFundsResult,
    pub verdict: SparkRecoveryVerdict,
}

const CLAIM_DEFERRED_PREFIX: &str = "Claim deferred: required fee (";
const CLAIM_DEFERRED_MID: &str = " sats) exceeds ceiling (";
const CLAIM_DEFERRED_SUFFIX: &str = " sats)";

/// Format the canonical error message when a deposit claim is deferred because the
/// required fee exceeds the approved ceiling.
pub fn format_claim_deferred_max_fee(required_fee_sats: u64, max_fee_sats: u64) -> String {
    format!(
        "{CLAIM_DEFERRED_PREFIX}{required_fee_sats}{CLAIM_DEFERRED_MID}{max_fee_sats}{CLAIM_DEFERRED_SUFFIX}"
    )
}

/// Parse `(required_fee_sats, max_fee_sats)` from a deferred-claim max-fee error string
/// (with or without a `"Spark SDK error: "` wrapper prefix).
pub fn parse_claim_deferred_max_fee(msg: &str) -> Option<(u64, u64)> {
    let trimmed = msg.trim();
    let body = trimmed
        .strip_prefix("Spark SDK error:")
        .map(str::trim)
        .unwrap_or(trimmed);
    let rest = body.strip_prefix(CLAIM_DEFERRED_PREFIX)?;
    let (req_str, tail) = rest.split_once(CLAIM_DEFERRED_MID)?;
    let max_str = tail.strip_suffix(CLAIM_DEFERRED_SUFFIX)?;
    let required_fee_sats = req_str.parse::<u64>().ok()?;
    let max_fee_sats = max_str.parse::<u64>().ok()?;
    Some((required_fee_sats, max_fee_sats))
}

/// Resolve the outcome of `claim_deposit` when the user explicitly chose Standard Claim
/// (`ClaimPath::Mature`) on an immature deposit with a fee ceiling strictly below the
/// Early Claim fee.
///
/// The underlying SDK persists `approved_cap_sats` on the deposit row before attempting
/// early claim, which then defers with `MaxFeeExceeded` when `required_fee > approved_cap`.
/// That expected deferral is converted into a clear informational confirmation message,
/// while all genuine failures remain `Err`.
pub fn resolve_maturity_cap_claim_result(
    result: Result<String, String>,
    approved_cap_sats: u64,
    confirmations_required: u32,
) -> Result<String, String> {
    match result {
        Ok(msg) => Ok(msg),
        Err(err) => {
            if let Some((required_fee_sats, max_fee_sats)) = parse_claim_deferred_max_fee(&err)
                && max_fee_sats == approved_cap_sats
                && required_fee_sats > approved_cap_sats
            {
                Ok(format!(
                    "Saved {approved_cap_sats} sats fee ceiling — deposit will auto-claim at {confirmations_required} confirmations."
                ))
            } else {
                Err(err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferred_max_fee_format_parse_and_maturity_resolution_roundtrip() {
        let raw = format_claim_deferred_max_fee(2_500, 600);
        assert_eq!(parse_claim_deferred_max_fee(&raw), Some((2_500, 600)));

        let wrapped = crate::SparkError::Sdk(raw.clone()).to_string();
        assert_eq!(parse_claim_deferred_max_fee(&wrapped), Some((2_500, 600)));
        assert_eq!(parse_claim_deferred_max_fee("Early claim declined: busy"), None);

        let ok_notice = resolve_maturity_cap_claim_result(Err(wrapped), 600, 3)
            .expect("maturity deferral below early fee should become informational Ok");
        assert!(ok_notice.contains("Saved 600 sats fee ceiling"));
        assert!(ok_notice.contains("3 confirmations"));

        // Unrelated errors or mismatched ceiling stay Err.
        assert!(resolve_maturity_cap_claim_result(Err("network timeout".into()), 600, 3).is_err());
        assert!(
            resolve_maturity_cap_claim_result(
                Err(format_claim_deferred_max_fee(2_500, 500)),
                600,
                3
            )
            .is_err()
        );
    }
}
