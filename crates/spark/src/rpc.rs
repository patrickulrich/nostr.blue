//! Canonical JSON-RPC request/response/event contract between the main-thread
//! Web WASM client (`src/stores/spark/worker_client.rs`), `/spark-worker.js`,
//! and the lazy-loaded Spark Web Worker WASM sidecar (`crates/spark-wasm`).

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::models::{
    SparkEventSummary, SparkLightningAddress, SparkNetwork, SparkOnchainSpeed, SparkParsedInput,
    SparkPayOutcome, SparkPaymentRow, SparkSendPreview, SparkTransferAuth, SparkWalletSnapshot,
    SparkWithdrawOutcome, SparkWithdrawQuote,
};

/// Wire-safe connection parameters passed over same-origin Worker `postMessage`
/// (zeroized on drop and redacted in `Debug`).
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct SparkConnectRpc {
    pub mnemonic: String,
    pub api_key: Option<String>,
    #[zeroize(skip)]
    pub network: SparkNetwork,
    pub lnurl_domain: Option<String>,
    #[zeroize(skip)]
    pub private_enabled_default: bool,
    pub storage_key: String,
    #[zeroize(skip)]
    pub in_memory_storage: bool,
}

impl std::fmt::Debug for SparkConnectRpc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SparkConnectRpc")
            .field("mnemonic", &"<redacted>")
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("network", &self.network)
            .field("lnurl_domain", &self.lnurl_domain)
            .field("private_enabled_default", &self.private_enabled_default)
            .field("storage_key", &self.storage_key)
            .field("in_memory_storage", &self.in_memory_storage)
            .finish()
    }
}

/// Requests sent from the main thread to the Spark Web Worker sidecar.
#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SparkWorkerRequest {
    DeriveIdentityPubkey {
        mnemonic: String,
        network: SparkNetwork,
    },
    Connect {
        handle_id: u64,
        #[serde(flatten)]
        config: SparkConnectRpc,
        /// When `true`, attaches an SDK event listener streaming `SparkWorkerEvent`.
        emit_events: bool,
    },
    Disconnect {
        handle_id: u64,
    },
    SyncWallet {
        handle_id: u64,
    },
    Snapshot {
        handle_id: u64,
        ensure_synced: bool,
    },
    PayBolt11Verified {
        handle_id: u64,
        bolt11: String,
        amount_sats_override: Option<u64>,
        idempotency_key: Option<String>,
        timeout_secs: Option<u32>,
    },
    ParseInput {
        handle_id: u64,
        raw: String,
    },
    PreviewSend {
        handle_id: u64,
        input: String,
        amount_sats: Option<u64>,
        comment: Option<String>,
        fees_included: bool,
    },
    ExecuteSend {
        handle_id: u64,
        input: String,
        amount_sats: Option<u64>,
        comment: Option<String>,
        speed: SparkOnchainSpeed,
        fees_included: bool,
    },
    ClaimLnurlWithdraw {
        handle_id: u64,
        lnurl_input: String,
        amount_sats: u64,
    },
    CreateBolt11Invoice {
        handle_id: u64,
        amount_sats: Option<u64>,
        description: Option<String>,
        expiry_secs: Option<u32>,
    },
    CreateSparkInvoice {
        handle_id: u64,
        amount_sats: Option<u64>,
        description: Option<String>,
        expiry_time: Option<u64>,
    },
    GetSparkAddress {
        handle_id: u64,
    },
    CheckLightningAddressAvailable {
        handle_id: u64,
        username: String,
    },
    RegisterLightningAddress {
        handle_id: u64,
        username: String,
        description: Option<String>,
    },
    DeleteLightningAddress {
        handle_id: u64,
    },
    AuthorizeLightningAddressTransfer {
        handle_id: u64,
        transferee_pubkey: String,
    },
    ClaimLightningAddressTransfer {
        handle_id: u64,
        authorization: SparkTransferAuth,
        description: Option<String>,
    },
    GetBitcoinDepositAddress {
        handle_id: u64,
        new_address: bool,
    },
    ClaimDeposit {
        handle_id: u64,
        txid: String,
        vout: u32,
        leeway_sat_per_vbyte: u64,
    },
    RefundDeposit {
        handle_id: u64,
        txid: String,
        vout: u32,
        destination_address: String,
        fee_sat_per_vbyte: u64,
    },
    QuoteFullDrainWithdraw {
        handle_id: u64,
        destination_address: String,
        speed: SparkOnchainSpeed,
    },
    ExecuteQuotedWithdraw {
        handle_id: u64,
        confirmed: SparkWithdrawQuote,
    },
    OptimizeLeaves {
        handle_id: u64,
    },
    SetPrivateMode {
        handle_id: u64,
        enabled: bool,
    },
    ExportUnilateralExitState {
        handle_id: u64,
    },
}

/// Typed responses returned by the Spark Web Worker sidecar.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum SparkWorkerResponse {
    Unit,
    Bool(bool),
    U32(u32),
    String(String),
    Snapshot(Box<SparkWalletSnapshot>),
    PayOutcome(SparkPayOutcome),
    ParsedInput(SparkParsedInput),
    SendPreview(SparkSendPreview),
    PaymentRow(Box<SparkPaymentRow>),
    OptPaymentRow(Option<Box<SparkPaymentRow>>),
    LightningAddress(SparkLightningAddress),
    TransferAuth(SparkTransferAuth),
    WithdrawQuote(SparkWithdrawQuote),
    WithdrawOutcome(SparkWithdrawOutcome),
}

/// Unsolicited SDK event pushed from the Spark Web Worker back to the main thread.
#[derive(Debug, Serialize, Deserialize)]
pub struct SparkWorkerEvent {
    pub handle_id: u64,
    pub event: SparkEventSummary,
}
