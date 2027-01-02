//! Cashu wallet data types
//!
//! All data structures used throughout the cashu wallet module.
use dioxus_stores::Store;
use nostr::nips::nip60::TransactionDirection;
use serde::{Deserialize, Serialize};
/// Default unit for Cashu proofs (per NIP-60 spec, defaults to "sat")
pub fn default_unit() -> String {
    "sat".to_string()
}
/// Proof state enum aligned with CDK's State
/// This replaces the dual is_pending/is_spent boolean flags to provide a single source of truth
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ProofState {
    #[default]
    Unspent,
    Pending,
    Reserved,
    PendingSpent,
    Spent,
}
impl ProofState {
    /// Returns true if the proof is available for spending
    pub fn is_spendable(&self) -> bool {
        matches!(self, ProofState::Unspent)
    }
    /// Returns true if the proof is in any pending state
    pub fn is_pending(&self) -> bool {
        matches!(
            self,
            ProofState::Pending | ProofState::Reserved | ProofState::PendingSpent
        )
    }
}
/// Options for receive operations
///
/// Follows CDK's ReceiveOptions pattern for P2PK/HTLC unlocking and DLEQ enforcement.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReceiveOptions {
    /// HTLC preimages for unlocking hash-locked tokens (NUT-14)
    /// Map of hash -> preimage (both as hex strings)
    pub preimages: Vec<String>,
    /// Require valid DLEQ proofs (NUT-12) on every proof in the token.
    ///
    /// When `false` (default), CDK still verifies any DLEQ proof that is
    /// present without rejecting tokens that omit DLEQ proofs.
    pub require_dleq: bool,
}
/// DLEQ proof data (preserves P2PK verification capability)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DleqData {
    pub e: String,
    pub s: String,
    pub r: String,
}
/// Custom deserialization structure for proofs (allows missing fields)
/// Uses uppercase "C" per NIP-60 spec, with alias for backward compatibility
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ProofData {
    #[serde(default)]
    pub id: String,
    pub amount: u64,
    pub secret: String,
    #[serde(default, rename = "C", alias = "c")]
    pub c: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub witness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dleq: Option<DleqData>,
    /// NUT-28 ephemeral pubkey (`p2pk_e`) for P2BK-blinded proofs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p2pk_e: Option<String>,
    /// Proof state aligned with CDK's State enum
    #[serde(skip)]
    pub state: ProofState,
    /// Transaction ID this proof is associated with (for Reserved/PendingSpent states)
    #[serde(skip)]
    pub transaction_id: Option<u64>,
    /// Timestamp (seconds since epoch) when state was last set (for timeout detection)
    #[serde(skip)]
    pub state_set_at: Option<u64>,
}
/// Extended Cashu proof with P2PK support (superset of nostr::nips::nip60::CashuProof)
/// Preserves witness and DLEQ fields for P2PK verification while maintaining NIP-60 compatibility
/// Uses uppercase "C" per NIP-60 spec, with alias for backward compatibility
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtendedCashuProof {
    pub id: String,
    pub amount: u64,
    pub secret: String,
    #[serde(rename = "C", alias = "c")]
    pub c: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub witness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dleq: Option<DleqData>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p2pk_e: Option<String>,
}
impl From<ProofData> for ExtendedCashuProof {
    fn from(p: ProofData) -> Self {
        Self {
            id: p.id,
            amount: p.amount,
            secret: p.secret,
            c: p.c,
            witness: p.witness,
            dleq: p.dleq,
            p2pk_e: p.p2pk_e,
        }
    }
}
/// Custom deserialization structure for token events (more lenient than rust-nostr)
/// Includes unit field per NIP-60 spec
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenEventData {
    pub mint: String,
    #[serde(default = "default_unit")]
    pub unit: String,
    pub proofs: Vec<ProofData>,
    #[serde(default)]
    pub del: Vec<String>,
}
/// Extended token event with P2PK support (extends rust-nostr's TokenEvent)
/// Uses ExtendedCashuProof instead of CashuProof to preserve witness/DLEQ fields
/// Includes unit field per NIP-60 spec
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtendedTokenEvent {
    pub mint: String,
    #[serde(default = "default_unit")]
    pub unit: String,
    pub proofs: Vec<ExtendedCashuProof>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub del: Vec<String>,
}
/// Wallet state containing configuration
#[derive(Clone, Debug, PartialEq)]
pub struct WalletState {
    /// Wallet private key (None when no wallet exists)
    pub privkey: Option<String>,
    pub mints: Vec<String>,
    pub initialized: bool,
}
/// Sync state for incremental Nostr event fetching
/// Tracks last sync timestamps to avoid fetching all events every time
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncState {
    /// Last successful Kind 7375 (token) fetch timestamp
    pub last_token_sync: u64,
    /// Last successful Kind 7376 (history) fetch timestamp
    pub last_history_sync: u64,
    /// Last successful Kind 5 (deletion) fetch timestamp
    pub last_deletion_sync: u64,
    /// Set of known token event IDs for reconciliation
    #[serde(default)]
    pub known_token_event_ids: std::collections::HashSet<String>,
}
/// Token data with event metadata
/// Uses ProofData instead of CashuProof to preserve witness/DLEQ for P2PK support
#[derive(Clone, Debug, PartialEq)]
pub struct TokenData {
    pub event_id: String,
    pub mint: String,
    pub unit: String,
    pub proofs: Vec<ProofData>,
    pub created_at: u64,
}
/// Transaction history item with event metadata
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryItem {
    pub event_id: String,
    pub direction: TransactionDirection,
    pub amount: u64,
    pub unit: String,
    pub created_at: u64,
    pub created_tokens: Vec<String>,
    pub destroyed_tokens: Vec<String>,
    pub redeemed_events: Vec<String>,
}
/// Wallet loading status
#[derive(Clone, Debug, PartialEq)]
pub enum WalletStatus {
    Uninitialized,
    Loading,
    /// Wallet initialized, background recovery/sync in progress
    Recovering,
    Ready,
    Error(String),
}
/// Transaction lifecycle status
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TransactionStatus {
    /// Transaction created but not yet prepared
    Draft,
    /// Proofs selected/swapped, ready for execution
    Prepared,
    /// Offline receive prepared
    PreparedOffline,
    /// Transaction submitted, waiting for confirmation
    Pending,
    /// Transaction failed, proofs returned to spendable
    Reverted,
    /// Proofs recovered after failure
    Recovered,
    /// Transaction completed successfully
    Completed,
    /// Transaction failed with error
    Error(String),
    /// Transaction blocked (e.g., P2PK locktime not reached)
    Blocked,
    /// Quote or token expired
    Expired,
}
/// Transaction type for lifecycle tracking
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TransactionType {
    /// Ecash send
    Send,
    /// Ecash receive
    Receive,
    /// Offline receive
    ReceiveOffline,
    /// Lightning receive (mint)
    Topup,
    /// Lightning send (melt)
    Transfer,
}
/// Status update entry for transaction history (legacy)
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransactionStatusUpdate {
    pub status: TransactionStatus,
    pub timestamp: u64,
    pub message: Option<String>,
    pub fee_paid: Option<u64>,
}
/// Active transaction tracking (local-only, not persisted to Nostr)
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActiveTransaction {
    pub id: u64,
    pub tx_type: TransactionType,
    pub amount: u64,
    pub unit: String,
    pub mint_url: String,
    pub status: TransactionStatus,
    pub proof_secrets: Vec<String>,
    pub quote_id: Option<String>,
    pub memo: Option<String>,
    pub expires_at: Option<u64>,
    pub created_at: u64,
    pub updated_at: u64,
    pub history: Vec<TransactionStatusUpdate>,
}
pub use nostrblue_protocol::cashu_types::{
    CashuCurrencyUnit, CashuMeltQuoteDto, CashuMeltQuoteState as MeltQuoteState,
    CashuMintQuoteDto, CashuMintQuoteState as MintQuoteState,
};
/// Mint quote information (lightning receive)
/// Wraps Cashu engine quote response with mint_url context
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MintQuoteInfo {
    pub quote_id: String,
    pub invoice: String,
    pub amount: u64,
    pub expiry: Option<u64>,
    pub mint_url: String,
    /// Currency unit of the quote (defaults to `"sat"` for legacy persisted records).
    #[serde(default = "default_unit")]
    pub unit: String,
}
impl MintQuoteInfo {
    /// Create from Cashu engine `CashuMintQuoteDto`.
    pub fn from_dto(quote: &CashuMintQuoteDto) -> Self {
        Self {
            quote_id: quote.quote_id.clone(),
            invoice: quote.invoice.clone(),
            amount: quote.amount.unwrap_or(0),
            expiry: Some(quote.expiry),
            mint_url: quote.mint_url.clone(),
            unit: nostrblue_protocol::cashu_types::normalize_cashu_unit(&quote.unit),
        }
    }
}
/// Melt quote information (lightning send)
/// Wraps Cashu engine quote response with mint_url context
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeltQuoteInfo {
    pub quote_id: String,
    pub invoice: String,
    pub amount: u64,
    pub fee_reserve: u64,
    pub mint_url: String,
    pub expiry: Option<u64>,
    /// Currency unit of the quote (defaults to `"sat"` for legacy persisted records).
    #[serde(default = "default_unit")]
    pub unit: String,
}
impl MeltQuoteInfo {
    /// Create from Cashu engine `CashuMeltQuoteDto`.
    pub fn from_dto(quote: &CashuMeltQuoteDto) -> Self {
        Self {
            quote_id: quote.quote_id.clone(),
            invoice: quote.invoice.clone(),
            amount: quote.amount,
            fee_reserve: quote.fee_reserve,
            mint_url: quote.mint_url.clone(),
            expiry: Some(quote.expiry),
            unit: nostrblue_protocol::cashu_types::normalize_cashu_unit(&quote.unit),
        }
    }

    /// Returns `true` when this melt quote targets a NUT-25 BOLT12 offer (`lno1…`).
    pub fn is_bolt12(&self) -> bool {
        let trimmed = self.invoice.trim();
        let stripped = trimmed
            .get(..10)
            .filter(|p| p.eq_ignore_ascii_case("lightning:"))
            .map(|_| &trimmed[10..])
            .unwrap_or(trimmed);
        stripped
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("lno1"))
    }
}
/// Melt progress tracking
#[derive(Clone, Debug, PartialEq)]
pub enum MeltProgress {
    CreatingQuote,
    QuoteCreated {
        quote_id: String,
        amount: u64,
        fee_reserve: u64,
        unit: String,
    },
    PreparingPayment,
    PayingInvoice,
    WaitingForConfirmation,
    Completed {
        total_paid: u64,
        fee_paid: u64,
        preimage: Option<String>,
        unit: String,
    },
    Failed {
        error: String,
    },
}
/// Transfer progress tracking
#[derive(Clone, Debug, PartialEq)]
pub enum TransferProgress {
    CreatingMintQuote,
    CreatingMeltQuote,
    QuotesReady {
        amount: u64,
        fee_estimate: u64,
        source_unit: String,
        target_unit: String,
    },
    Melting,
    WaitingForPayment,
    Minting,
    Completed {
        amount_received: u64,
        fees_paid: u64,
        source_unit: String,
        target_unit: String,
    },
    Failed {
        error: String,
    },
}
/// Transfer result
#[derive(Clone, Debug)]
pub struct TransferResult {
    pub amount_sent: u64,
    pub amount_received: u64,
    pub fees_paid: u64,
    pub source_unit: String,
    pub target_unit: String,
}
/// Sync result
#[derive(Clone, Debug, Default)]
pub struct SyncResult {
    pub spent_found: usize,
    pub pending_found: usize,
    pub proofs_cleaned: usize,
    /// Sat-only total cleaned (non-sat totals live in `cleaned_by_unit`).
    pub sats_cleaned: u64,
    pub cleaned_by_unit: Vec<(String, u64)>,
}
/// Result of a proof consolidation operation
#[derive(Clone, Debug)]
pub struct ConsolidationResult {
    /// Currency unit of the consolidated partition (`"sat"`, `"usd"`, ...).
    pub unit: String,
    /// Number of proofs before consolidation
    pub proofs_before: usize,
    /// Number of proofs after consolidation
    pub proofs_after: usize,
    /// Fee paid for the swap in minor units of [`Self::unit`] (usually 0)
    pub fee_paid: u64,
}
/// Mint information for display
#[derive(Clone, Debug, Default)]
pub struct MintInfoDisplay {
    pub name: Option<String>,
    pub description: Option<String>,
    pub description_long: Option<String>,
    pub supported_nuts: Vec<u8>,
    pub contact: Vec<(String, String)>,
    pub motd: Option<String>,
    pub version: Option<String>,
    pub supported_units: Vec<String>,
    pub mint_methods: Vec<(String, String)>,
    pub melt_methods: Vec<(String, String)>,
    pub mpp_methods: Vec<(String, String)>,
}
/// NIP-87: Discovered Cashu mint from kind:38172 events
#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveredMint {
    /// Mint URL
    pub url: String,
    /// Mint name (from content metadata or kind:0)
    pub name: Option<String>,
    /// Mint description
    pub description: Option<String>,
    /// Supported NUTs as comma-separated string
    pub nuts: Option<String>,
    /// Network (mainnet, testnet, etc.)
    pub network: Option<String>,
    /// Mint pubkey (d tag)
    pub mint_pubkey: Option<String>,
    /// Event author pubkey
    pub author_pubkey: String,
    /// Number of recommendations
    pub recommendation_count: usize,
    /// Number of unique followed (Web-of-Trust) pubkeys recommending this mint
    pub followed_recommender_count: usize,
    /// Recommenders (pubkeys of users who recommended this mint)
    pub recommenders: Vec<String>,
    /// Detailed recommendations with comments
    pub recommendations: Vec<MintRecommendation>,
}
/// NIP-87: Mint recommendation from kind:38000 events
#[derive(Clone, Debug, PartialEq)]
pub struct MintRecommendation {
    /// Recommender pubkey
    pub recommender: String,
    /// Review/comment content
    pub content: String,
}
/// Info needed to wait for a Nostr payment
#[derive(Clone, Debug)]
pub struct NostrPaymentWaitInfo {
    /// Request ID (UUID) for looking up this request
    pub request_id: String,
    /// Ephemeral secret key for receiving
    pub secret_key: nostr::key::SecretKey,
    /// Relays to listen on
    pub relays: Vec<String>,
    /// Public key to receive on
    pub pubkey: nostr::key::PublicKey,
    /// Expected minimum amount in sats (if specified in the payment request)
    pub expected_amount: Option<u64>,
    /// Normalized mint URLs accepted for this payment request
    pub accepted_mints: Vec<String>,
    /// Expected currency unit (supports `sat`, `msat`, `usd`, `eur`, and custom non-`auth` units).
    pub unit: CashuCurrencyUnit,
}
/// Payment request progress
#[derive(Clone, Debug, PartialEq)]
pub enum PaymentRequestProgress {
    /// Waiting for payment
    WaitingForPayment,
    /// Payment received
    Received { amount: u64, unit: String },
    /// Timeout or cancelled
    Cancelled,
    /// Error
    Error { message: String },
}
/// Store for wallet tokens with fine-grained reactivity
#[derive(Clone, Debug, Default, Store)]
pub struct WalletTokensStore {
    pub data: Vec<TokenData>,
}
/// Store for wallet history with fine-grained reactivity
#[derive(Clone, Debug, Default, Store)]
pub struct WalletHistoryStore {
    pub data: Vec<HistoryItem>,
}
/// Store for pending mint quotes
#[derive(Clone, Debug, Default, Store)]
pub struct PendingMintQuotesStore {
    pub data: Vec<MintQuoteInfo>,
}
/// Store for pending melt quotes
#[derive(Clone, Debug, Default, Store)]
pub struct PendingMeltQuotesStore {
    pub data: Vec<MeltQuoteInfo>,
}
/// Event type for pending Nostr event publication
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::enum_variant_names)]
pub enum PendingEventType {
    TokenEvent,
    DeletionEvent,
    HistoryEvent,
    QuoteEvent,
    WalletSnapshot,
    /// NIP-61 nutzap events (kind 9321)
    NutzapEvent,
}
/// Pending Nostr event awaiting publication
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingNostrEvent {
    pub id: String,
    pub builder_json: String,
    pub event_type: PendingEventType,
    pub created_at: u64,
    pub retry_count: u32,
    /// Timestamp of last retry attempt (for proper backoff calculation)
    #[serde(default)]
    pub last_retry_at: Option<u64>,
    /// For TokenEvents: links pending event to token in WALLET_TOKENS
    /// Used to update event_id when background publish succeeds
    #[serde(default)]
    pub pending_token_id: Option<String>,
    /// Mint URL for recovery context if token lookup fails
    #[serde(default)]
    pub mint_url: Option<String>,
    /// Amount for a history event that should be created after a token retry succeeds
    #[serde(default)]
    pub history_amount: Option<u64>,
    /// History type to recreate after a token retry succeeds
    #[serde(default)]
    pub history_type: Option<String>,
    /// Real Nostr event id after publish succeeds but follow-up work still needs retry
    #[serde(default)]
    pub published_event_id: Option<String>,
}
/// Counter backup for mint removal/re-addition
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CounterBackup {
    pub mint_url: String,
    pub counters: Vec<(String, u64)>,
    pub created_at: u64,
}
/// Recovery result
#[derive(Clone, Debug, Default)]
pub struct RecoveryResult {
    /// Sat-only recovered amount (per-unit breakdown lives in `recovered_by_unit`).
    pub recovered_amount: u64,
    pub recovered_by_unit: Vec<(String, u64)>,
    pub message: Option<String>,
}
impl RecoveryResult {
    pub fn none() -> Self {
        Self::default()
    }
}
/// Result type for melt recovery operations (CDK 0.14.2+)
#[derive(Clone, Debug, Default)]
pub struct MeltRecoveryResult {
    /// Number of melt quotes checked
    pub quotes_checked: usize,
    /// Number of quotes that were paid
    pub quotes_paid: usize,
    /// Amount of change recovered (strictly `"sat"`)
    pub change_recovered: u64,
    /// Per-unit change recovered across all units (`(unit, amount)`).
    pub change_by_unit: Vec<(String, u64)>,
    /// Errors encountered during recovery
    pub errors: Vec<String>,
}
/// Result of orphan proof sync operation (CDK → NIP-60)
///
/// Tracks proofs found in CDK's IndexedDB that were not in WALLET_TOKENS,
/// verified with mint via NUT-07, and published to Nostr.
#[derive(Clone, Debug, Default)]
pub struct OrphanSyncResult {
    /// Number of orphaned proofs recovered and published to NIP-60
    pub proofs_recovered: usize,
    /// Total sats recovered from orphaned proofs (strictly `"sat"`).
    pub sats_recovered: u64,
    /// Per-unit orphaned totals recovered (`(unit, amount)`).
    pub recovered_by_unit: Vec<(String, u64)>,
    /// Errors encountered during sync
    pub errors: Vec<String>,
}
/// Maximum time a proof can be Reserved before checking mint state (10 minutes)
pub const RESERVED_PROOF_TIMEOUT_SECS: u64 = 600;
/// Maximum time a proof can be PendingSpent before checking mint state (30 minutes)
pub const PENDING_SPENT_TIMEOUT_SECS: u64 = 1800;
/// Maximum time for in-flight melt before checking quote status (5 minutes)
pub const IN_FLIGHT_MELT_TIMEOUT_SECS: u64 = 300;
/// In-flight melt request for crash recovery
///
/// Persisted BEFORE the melt network call to ensure we can recover
/// change proofs if the app crashes during the operation.
///
/// SAFETY: This data enables NUT-07 verification and change recovery
/// without relying on wallet state that may be lost in a crash.
#[derive(Clone, Serialize, Deserialize)]
pub struct InFlightMeltRequest {
    /// Unique transaction ID for this melt operation
    pub transaction_id: String,
    /// Mint URL where the melt is being performed
    pub mint_url: String,
    /// Melt quote ID from the mint
    pub quote_id: String,
    /// Proofs being used for this melt (serialized for recovery)
    pub proofs_used: Vec<ProofData>,
    /// Amount being melted (excluding fees)
    pub amount: u64,
    /// Fee reserve for this melt
    pub fee_reserve: u64,
    /// Timestamp when request was created (seconds since epoch)
    pub created_at: u64,
    /// Currency unit of the melt operation (defaults to `"sat"` for legacy persisted records).
    #[serde(default = "default_unit")]
    pub unit: String,
}
/// Operation types for in-flight send/swap requests
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationType {
    /// Standard send operation
    Send,
    /// P2PK locked send operation
    SendP2pk,
    /// Token swap/consolidation operation
    Swap,
}
impl std::fmt::Display for OperationType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OperationType::Send => write!(f, "send"),
            OperationType::SendP2pk => write!(f, "send_p2pk"),
            OperationType::Swap => write!(f, "swap"),
        }
    }
}
/// Tracks in-flight send/swap operations for crash recovery and proof protection
///
/// Similar to InFlightMeltRequest but for send/swap operations that don't have
/// their own tracking. This ensures proof_recovery doesn't reclaim proofs that
/// are actively being used in send/swap operations.
///
/// SAFETY: Without this tracking, recover_reserved_proofs() could incorrectly
/// reclaim proofs from active send/swap operations, causing fund loss.
#[derive(Clone, Serialize, Deserialize)]
pub struct InFlightSendRequest {
    /// Unique transaction ID ("send_{uuid}" or "swap_{uuid}")
    pub transaction_id: String,
    /// Mint URL where the operation is being performed
    pub mint_url: String,
    /// Secrets of proofs being used (for filtering in recovery)
    pub proof_secrets: Vec<String>,
    /// Amount being sent/swapped
    pub amount: u64,
    /// Operation type (send, send_p2pk, or swap)
    pub operation_type: OperationType,
    /// Timestamp when request was created (seconds since epoch)
    pub created_at: u64,
    /// Currency unit of the send/swap operation (defaults to `"sat"` for legacy records).
    #[serde(default = "default_unit")]
    pub unit: String,
}
/// Manual Debug for ProofData - omits sensitive cryptographic fields
/// Following rust-nostr Keys pattern: only show non-sensitive fields
impl std::fmt::Debug for ProofData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProofData")
            .field("id", &self.id)
            .field("amount", &self.amount)
            .finish_non_exhaustive()
    }
}
/// Manual Debug for InFlightMeltRequest - redacts proof data
/// Following rust-nostr ConversationKey pattern: <sensitive> marker
impl std::fmt::Debug for InFlightMeltRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InFlightMeltRequest")
            .field("transaction_id", &self.transaction_id)
            .field("mint_url", &self.mint_url)
            .field("quote_id", &self.quote_id)
            .field(
                "proofs_used",
                &format!("<{} proofs, sensitive>", self.proofs_used.len()),
            )
            .field("amount", &self.amount)
            .field("fee_reserve", &self.fee_reserve)
            .field("created_at", &self.created_at)
            .finish()
    }
}
/// Manual Debug for InFlightSendRequest - redacts proof secrets
/// Following rust-nostr ConversationKey pattern: <sensitive> marker
impl std::fmt::Debug for InFlightSendRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InFlightSendRequest")
            .field("transaction_id", &self.transaction_id)
            .field("mint_url", &self.mint_url)
            .field(
                "proof_secrets",
                &format!("<{} secrets, sensitive>", self.proof_secrets.len()),
            )
            .field("amount", &self.amount)
            .field("operation_type", &self.operation_type)
            .field("created_at", &self.created_at)
            .finish()
    }
}
