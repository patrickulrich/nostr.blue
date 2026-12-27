//! SDK-free models exposed by `nostrblue-spark` to `nostr.blue`'s stores,
//! payment coordinator, and `/sparkwallet` UI.

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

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
#[derive(Clone, PartialEq, Eq)]
pub struct SparkProxyConfig {
    pub host: String,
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

/// Initialization parameters for connecting [`crate::SparkWalletEngine`].
#[derive(Clone)]
pub struct SparkInitConfig {
    pub mnemonic: Zeroizing<String>,
    pub api_key: Option<Zeroizing<String>>,
    pub network: SparkNetwork,
    pub lnurl_domain: Option<String>,
    pub proxy: Option<SparkProxyConfig>,
    pub private_enabled_default: bool,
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

/// Explicit 3-state payment status (never collapse `Failed` into `Completed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SparkPaymentStatus {
    Completed,
    Pending,
    Failed,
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
