//! Canonical JSON-RPC request/response/event contract between the main-thread
//! Web WASM client (`src/stores/spark/worker_client.rs`), `/spark-worker.js`,
//! and the lazy-loaded Spark Web Worker WASM sidecar (`crates/spark-wasm`).

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::error::SparkError;
use crate::models::{
    SparkCheckRecoverFundsResult, SparkClaimDepositQuote, SparkDepositMaxFee, SparkEventSummary,
    SparkExitStateExport, SparkExitStateImportResult, SparkLightningAddress, SparkNetwork,
    SparkOnchainSpeed, SparkParsedInput, SparkPayOutcome, SparkPaymentRow, SparkPaymentsPage,
    SparkPaymentsPageQuery, SparkPrepareRecoverFundsResult, SparkRecoverFundsResult,
    SparkRecoverySelection, SparkSendPreview, SparkTransferAuth, SparkWalletSnapshot,
    SparkWithdrawOutcome, SparkWithdrawQuote,
};

/// Transparent serde-compatible string wrapper that zeroizes its heap buffer on drop
/// and redacts itself in `Debug` output.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(transparent)]
pub struct SecretRpcString(pub String);

impl std::ops::Deref for SecretRpcString {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<str> for SecretRpcString {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for SecretRpcString {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl std::fmt::Debug for SecretRpcString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("\"<redacted>\"")
    }
}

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
    #[serde(default)]
    #[zeroize(skip)]
    pub max_deposit_claim_fee: Option<SparkDepositMaxFee>,
    #[serde(default)]
    #[zeroize(skip)]
    pub real_time_sync_enabled: bool,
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
            .field("max_deposit_claim_fee", &self.max_deposit_claim_fee)
            .field("real_time_sync_enabled", &self.real_time_sync_enabled)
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
        mnemonic: SecretRpcString,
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
    ListPaymentsPage {
        handle_id: u64,
        query: SparkPaymentsPageQuery,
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
        #[serde(default)]
        quote_id: Option<String>,
        #[serde(default)]
        idempotency_key: Option<String>,
    },
    GetPayment {
        handle_id: u64,
        payment_id: String,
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
    FetchClaimDepositQuote {
        handle_id: u64,
        txid: String,
        vout: u32,
    },
    ClaimDeposit {
        handle_id: u64,
        txid: String,
        vout: u32,
        max_fee: SparkDepositMaxFee,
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
    ImportUnilateralExitState {
        handle_id: u64,
        exit_state: String,
    },
    PrepareRecoverFunds {
        handle_id: u64,
        destination: String,
        fee_rate_sat_per_vbyte: u64,
        selection: SparkRecoverySelection,
    },
    RecoverFunds {
        handle_id: u64,
        prepared_json: String,
        #[serde(default)]
        cooperative_only: bool,
    },
    CheckRecoverFunds {
        handle_id: u64,
        recovery_json: String,
    },
}

/// Typed responses returned by the Spark Web Worker sidecar.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum SparkWorkerResponse {
    Unit,
    Error(SparkError),
    Bool(bool),
    U32(u32),
    String(String),
    Snapshot(Box<SparkWalletSnapshot>),
    PaymentsPage(SparkPaymentsPage),
    PayOutcome(SparkPayOutcome),
    ParsedInput(SparkParsedInput),
    SendPreview(SparkSendPreview),
    PaymentRow(Box<SparkPaymentRow>),
    OptPaymentRow(Option<Box<SparkPaymentRow>>),
    LightningAddress(SparkLightningAddress),
    TransferAuth(SparkTransferAuth),
    WithdrawQuote(SparkWithdrawQuote),
    WithdrawOutcome(SparkWithdrawOutcome),
    ClaimDepositQuote(SparkClaimDepositQuote),
    ExitStateExport(SparkExitStateExport),
    ExitStateImport(SparkExitStateImportResult),
    PrepareRecoverFunds(Box<SparkPrepareRecoverFundsResult>),
    RecoverFunds(Box<SparkRecoverFundsResult>),
    CheckRecoverFunds(Box<SparkCheckRecoverFundsResult>),
}

/// Unsolicited SDK event pushed from the Spark Web Worker back to the main thread.
#[derive(Debug, Serialize, Deserialize)]
pub struct SparkWorkerEvent {
    pub handle_id: u64,
    pub event: SparkEventSummary,
}

#[cfg(all(test, feature = "sdk"))]
mod tests {
    use super::*;
    use crate::models::{SparkPaymentDirection, SparkPaymentKind, SparkPaymentStatus};

    #[test]
    fn list_payments_page_rpc_json_roundtrip() {
        let req = SparkWorkerRequest::ListPaymentsPage {
            handle_id: 7,
            query: SparkPaymentsPageQuery {
                offset: 50,
                limit: 50,
                direction_filter: Some(vec![SparkPaymentDirection::Receive]),
                status_filter: Some(vec![SparkPaymentStatus::Completed]),
            },
        };
        let req_json = serde_json::to_string(&req).unwrap();
        let decoded_req: SparkWorkerRequest = serde_json::from_str(&req_json).unwrap();
        match decoded_req {
            SparkWorkerRequest::ListPaymentsPage { handle_id, query } => {
                assert_eq!(handle_id, 7);
                assert_eq!(query.offset, 50);
                assert_eq!(query.limit, 50);
                assert_eq!(
                    query.direction_filter,
                    Some(vec![SparkPaymentDirection::Receive])
                );
                assert_eq!(
                    query.status_filter,
                    Some(vec![SparkPaymentStatus::Completed])
                );
            }
            _ => panic!("expected ListPaymentsPage variant"),
        }

        let page = SparkPaymentsPage {
            payments: vec![SparkPaymentRow {
                id: "pay-1".into(),
                direction: SparkPaymentDirection::Receive,
                status: SparkPaymentStatus::Completed,
                kind: SparkPaymentKind::Lightning,
                amount_sats: Some(1_000),
                fees_sats: 0,
                token_display_amount: None,
                token_ticker: None,
                token_name: None,
                timestamp: 1_750_000_000,
                description: Some("zap".into()),
                invoice: None,
                payment_hash: None,
                preimage: None,
                txid: None,
                destination_address: None,
                lightning_address: None,
                is_conversion: false,
                conversion_label: None,
            }],
            has_more: true,
            next_offset: 51,
        };
        let resp = SparkWorkerResponse::PaymentsPage(page.clone());
        let resp_json = serde_json::to_string(&resp).unwrap();
        let decoded_resp: SparkWorkerResponse = serde_json::from_str(&resp_json).unwrap();
        match decoded_resp {
            SparkWorkerResponse::PaymentsPage(roundtripped) => assert_eq!(roundtripped, page),
            other => panic!("expected PaymentsPage variant, got {other:?}"),
        }
    }
}
