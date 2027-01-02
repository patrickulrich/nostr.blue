//! Persistent multi-federation SIP-0002 eCash wallet state structures.

use std::collections::{BTreeMap, BTreeSet};

use scruple_cash_core::serde_hex::{hex32, hex32_vec, opt_hex32, opt_hex_bytes};
use scruple_cash_core::{
    compute_commitment, compute_note_id, compute_nullifier, CompactNote, FederationInfo, Hash32,
    MeltSpeed, MeltState, MerklePath, MerkleSubtreeResponse, MintQuote, MonotonicCounterTracker,
    Network, RecoveryHintEnvelope,
};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::error::ScrupleResult;

/// Default per-federation soft balance cap (100 XSL = 10,000,000,000 grains).
pub const DEFAULT_SOFT_BALANCE_CAP_GRAINS: u64 = 10_000_000_000;

/// Lifecycle state of an eCash note owned by the wallet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EcashNoteState {
    Unspent,
    PendingSend { request_id: String },
    PendingMelt { quote_id: String },
    Spent,
}

/// Persisted SIP-0002 eCash note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EcashNote {
    pub id: String,
    #[serde(with = "hex32")]
    pub fed_id: Hash32,
    pub tree_id: u32,
    pub leaf_index: u32,
    pub amount: u64,
    #[serde(with = "hex32")]
    pub lock_hash: Hash32,
    #[serde(default, with = "opt_hex_bytes")]
    pub lock_desc: Option<Vec<u8>>,
    #[serde(with = "hex32")]
    pub secret: Hash32,
    /// `Some(counter)` for deterministic `scruple-ecash-hd-v1` seed-derived notes.
    pub hd_counter: Option<u32>,
    pub state: EcashNoteState,
    #[serde(default)]
    pub cached_path: Option<MerklePath>,
    #[serde(default, with = "opt_hex32")]
    pub cached_anchor_root: Option<Hash32>,
}

impl EcashNote {
    pub fn note_id(&self) -> Hash32 {
        compute_note_id(&self.secret)
    }

    pub fn commitment(&self) -> ScrupleResult<Hash32> {
        Ok(compute_commitment(
            &self.fed_id,
            self.tree_id,
            self.amount,
            &self.lock_hash,
            &self.note_id(),
        )?)
    }

    pub fn nullifier(&self) -> ScrupleResult<Hash32> {
        let cm = self.commitment()?;
        Ok(compute_nullifier(
            &self.fed_id,
            self.tree_id,
            &cm,
            &self.secret,
        ))
    }
}

/// Pending change or Path-B refund output held locally until an L1 melt settles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingOutputNote {
    #[serde(with = "hex32")]
    pub fed_id: Hash32,
    pub tree_id: u32,
    pub amount: u64,
    #[serde(with = "hex32")]
    pub lock_hash: Hash32,
    #[serde(with = "hex32")]
    pub secret: Hash32,
    pub hd_counter: u32,
}

/// Joined federation metadata, failover guardian URLs, optional browser CORS proxy,
/// soft cap, cached 1,024-leaf subtrees, and monotonic epoch watermarks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FederationRecord {
    pub info: FederationInfo,
    pub guardian_urls: Vec<String>,
    /// Optional user-configured HTTPS CORS proxy prefix for Web WASM sessions.
    #[serde(default)]
    pub cors_proxy_url: Option<String>,
    pub soft_balance_cap_grains: u64,
    /// Bounded in-memory LRU cache of public 1,024-leaf Merkle buckets (`#[serde(skip)]`
    /// keeps encrypted vault blobs lean while preserving fast repeated sends/receives).
    #[serde(skip)]
    pub cached_subtrees: BTreeMap<String, MerkleSubtreeResponse>,
    #[serde(default)]
    pub last_attested_epoch_id: u64,
    #[serde(default)]
    pub last_attested_epoch_timestamp: u64,
}

impl FederationRecord {
    pub fn subtree_key(tree_id: u32, bucket_index: u32) -> String {
        format!("{tree_id}:{bucket_index}")
    }
}

/// Recently issued mint quote retained in a bounded LRU (64 entries) so subsequent top-up L1
/// deposits to the same deposit address or oversized auto-split `_ext_` quotes are discovered
/// automatically during `recover_pending()` (`P1-1`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssuedMintQuoteRef {
    pub quote_id: String,
    #[serde(with = "hex32")]
    pub fed_id: Hash32,
    #[serde(default)]
    pub monitor_until_unix: u64,
    #[serde(default)]
    pub claim_key_index: Option<u32>,
    #[serde(default)]
    pub issued_at: u64,
}

/// Persisted L1 deposit mint quote awaiting confirmations / claim.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingMintQuoteRecord {
    #[serde(with = "hex32")]
    pub fed_id: Hash32,
    pub quote: MintQuote,
    #[serde(default)]
    pub allocated_counter: Option<(u32, u32)>,
    #[serde(default)]
    pub claim_key_index: Option<u32>,
    #[serde(default)]
    pub created_at: u64,
}

/// Write-ahead persisted record for an in-flight `send` swap.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingSendRecord {
    pub request_id: String,
    #[serde(with = "hex32")]
    pub fed_id: Hash32,
    pub suite_id: u8,
    pub gateway_url: String,
    pub in_tree_id: u32,
    pub out_tree_id: u32,
    pub input_note_ids: Vec<String>,
    #[serde(with = "hex32_vec")]
    pub input_nullifiers: Vec<Hash32>,
    pub change_counter: Option<u32>,
    pub change_amount: u64,
    /// Deterministic `scruple-ecash-send-secret-v1` counter when the recipient secret was derived
    /// from the master seed (`None` for explicit context-bound `secret_override` or self-swaps).
    #[serde(default)]
    pub send_counter: Option<u32>,
    #[serde(with = "hex32")]
    pub recipient_secret: Hash32,
    pub recipient_amount: u64,
    #[serde(default, with = "opt_hex_bytes")]
    pub recipient_lock_desc: Option<Vec<u8>>,
    #[serde(with = "hex32_vec")]
    pub out_commitments: Vec<Hash32>,
    #[serde(with = "hex32")]
    pub bind_digest: Hash32,
    #[serde(default)]
    pub recovery_hints: Vec<RecoveryHintEnvelope>,
    pub fee_grains: u64,
    pub memo: String,
    #[serde(default)]
    pub is_migration: bool,
    #[serde(default)]
    pub is_consolidation: bool,
    #[serde(default = "default_send_tx_kind")]
    pub tx_kind: EcashTxKind,
}

fn default_send_tx_kind() -> EcashTxKind {
    EcashTxKind::SendBearer
}

fn default_melt_speed() -> MeltSpeed {
    MeltSpeed::Batched
}

fn default_next_subseed_index() -> u32 {
    1
}

/// Serializable representation of a [`CompactNote`] for write-ahead receive recovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedCompactNote {
    pub tree_id: u32,
    pub leaf_index: u32,
    pub amount: u64,
    #[serde(with = "hex32")]
    pub secret: Hash32,
    #[serde(default, with = "opt_hex_bytes")]
    pub lock_desc: Option<Vec<u8>>,
}

impl From<&CompactNote> for PersistedCompactNote {
    fn from(cn: &CompactNote) -> Self {
        Self {
            tree_id: cn.tree_id,
            leaf_index: cn.leaf_index,
            amount: cn.amount,
            secret: cn.secret,
            lock_desc: cn.lock_desc.clone(),
        }
    }
}

impl PersistedCompactNote {
    pub fn to_compact_note(&self) -> CompactNote {
        CompactNote {
            tree_id: self.tree_id,
            leaf_index: self.leaf_index,
            amount: self.amount,
            secret: self.secret,
            lock_desc: self.lock_desc.clone(),
        }
    }
}

/// Spend-lock mode persisted on a [`PendingReceiveRecord`] so crash recovery
/// (`recover_pending_with_options`) replays HTLC claims/refunds and P2PK refunds
/// with the correct witness mode instead of failing under `ReceiveLockMode::Plain`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum PendingReceiveMode {
    #[default]
    Plain,
    HtlcClaim {
        #[serde(with = "hex32")]
        preimage: Hash32,
    },
    Refund,
    P2pkRefund,
}

impl Drop for PendingReceiveMode {
    fn drop(&mut self) {
        if let Self::HtlcClaim { preimage } = self {
            preimage.zeroize();
        }
    }
}

impl std::fmt::Debug for PendingReceiveMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Plain => write!(f, "Plain"),
            Self::HtlcClaim { .. } => f
                .debug_struct("HtlcClaim")
                .field("preimage", &"<redacted>")
                .finish(),
            Self::Refund => write!(f, "Refund"),
            Self::P2pkRefund => write!(f, "P2pkRefund"),
        }
    }
}

/// Write-ahead persisted record for an in-flight `receive` swap-on-receipt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingReceiveRecord {
    pub out_tree_id: u32,
    pub hd_counter: u32,
    pub request_id: String,
    pub token_str: String,
    /// Structured compact notes backup for batched multi-token receives so crashed batches
    /// remain 100% recoverable even if `token_str` was empty on legacy records.
    #[serde(default)]
    pub raw_notes: Vec<PersistedCompactNote>,
    pub fee_grains: u64,
    pub out_amount: u64,
    #[serde(default, with = "hex32_vec")]
    pub out_commitments: Vec<Hash32>,
    #[serde(default, with = "opt_hex32")]
    pub bind_digest: Option<Hash32>,
    #[serde(default)]
    pub recovery_hints: Vec<RecoveryHintEnvelope>,
    /// Lock-spend mode used when initiating this receive (defaults to `Plain` for legacy records).
    #[serde(default)]
    pub mode: PendingReceiveMode,
}

/// Write-ahead persisted record for an in-flight eCash -> L1 melt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingMeltRecord {
    pub quote_id: String,
    pub request_id: String,
    #[serde(with = "hex32")]
    pub fed_id: Hash32,
    pub in_tree_id: u32,
    pub out_tree_id: u32,
    pub target_address: String,
    pub amount_grains: u64,
    pub fee_reserve_grains: u64,
    pub input_note_ids: Vec<String>,
    #[serde(default, with = "hex32_vec")]
    pub input_nullifiers: Vec<Hash32>,
    pub pending_change_notes: Vec<PendingOutputNote>,
    pub pending_refund_note: Option<PendingOutputNote>,
    #[serde(default, with = "opt_hex32")]
    pub refund_note_id: Option<Hash32>,
    #[serde(default, with = "opt_hex32")]
    pub refund_lock_hash: Option<Hash32>,
    #[serde(default)]
    pub refund_recovery_hint: Option<RecoveryHintEnvelope>,
    #[serde(default, with = "hex32_vec")]
    pub out_commitments: Vec<Hash32>,
    #[serde(default, with = "hex32")]
    pub bind_digest: Hash32,
    #[serde(default)]
    pub recovery_hints: Vec<RecoveryHintEnvelope>,
    pub submitted: bool,
    pub state: MeltState,
    #[serde(default = "default_melt_speed")]
    pub speed: MeltSpeed,
    #[serde(default, with = "opt_hex32")]
    pub l1_txid: Option<Hash32>,
    #[serde(default)]
    pub created_at: u64,
}

/// Kind of user-facing eCash transaction history row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EcashTxKind {
    MintDeposit,
    Receive,
    SendBearer,
    SendTip,
    MeltWithdraw,
    TreeMigration,
    Consolidation,
    Reclaim,
    Restored,
}

/// Lifecycle status of a locally created outgoing bearer `scashA...` token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutgoingTokenStatus {
    Unclaimed,
    Claimed,
    Reclaimed,
}

/// Persisted outgoing bearer token so users can check claim status, re-copy/QR,
/// or 1-click cancel & reclaim unclaimed funds back to their Spending balance.
///
/// Zeroizes the secret bearer `token` string on drop.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct OutgoingTokenRecord {
    #[zeroize(skip)]
    pub id: String,
    #[serde(with = "hex32")]
    #[zeroize(skip)]
    pub fed_id: Hash32,
    #[zeroize(skip)]
    pub amount_grains: u64,
    #[zeroize(skip)]
    pub fee_grains: u64,
    #[serde(default)]
    #[zeroize(skip)]
    pub memo: String,
    /// Raw bearer `scashA...` token string (zeroized on drop and redacted in `Debug` output).
    pub token: String,
    #[zeroize(skip)]
    pub tree_id: u32,
    #[serde(default)]
    #[zeroize(skip)]
    pub leaf_indices: Vec<u32>,
    #[serde(default)]
    #[zeroize(skip)]
    pub nullifiers_hex: Vec<String>,
    #[zeroize(skip)]
    pub created_at: u64,
    #[zeroize(skip)]
    pub status: OutgoingTokenStatus,
    /// Deterministic `scruple-ecash-send-secret-v1` counter used when creating this token (if any).
    #[serde(default)]
    #[zeroize(skip)]
    pub send_counter: Option<u32>,
    /// True if the outgoing note carries a conditional lock descriptor (P2PK / HTLC).
    #[serde(default)]
    #[zeroize(skip)]
    pub has_lock_descriptor: bool,
}

impl std::fmt::Debug for OutgoingTokenRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutgoingTokenRecord")
            .field("id", &self.id)
            .field("fed_id", &hex::encode(self.fed_id))
            .field("amount_grains", &self.amount_grains)
            .field("status", &self.status)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// Encrypted B12 recovery snapshot for a minted P2PK tip whose `kind:9322` Nostr event
/// failed to sign or publish (`P1-7`). Persisted strictly inside the encrypted eCash vault
/// blob (never in plaintext `platform::storage`). Zeroizes `token` and `salt_hex` on drop.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct StoredUnsentTipRecord {
    #[zeroize(skip)]
    pub id: String,
    #[zeroize(skip)]
    pub recipient_pubkey: String,
    #[zeroize(skip)]
    pub fed_id: String,
    #[zeroize(skip)]
    pub amount_grains: u64,
    #[serde(default)]
    #[zeroize(skip)]
    pub comment: String,
    /// Raw `scashA...` token string (zeroized on drop and redacted in `Debug` output).
    pub token: String,
    #[serde(default)]
    pub salt_hex: Option<String>,
    #[serde(default)]
    #[zeroize(skip)]
    pub gateway_url: Option<String>,
    #[serde(default)]
    #[zeroize(skip)]
    pub locktime: u64,
    #[serde(default)]
    #[zeroize(skip)]
    pub anonymous: bool,
    #[zeroize(skip)]
    pub created_at: u64,
    #[serde(default)]
    #[zeroize(skip)]
    pub last_error: String,
    #[serde(default)]
    #[zeroize(skip)]
    pub target_event_id: Option<String>,
    #[serde(default)]
    #[zeroize(skip)]
    pub target_coordinate: Option<String>,
    #[serde(default)]
    #[zeroize(skip)]
    pub target_kind: Option<u16>,
}

impl std::fmt::Debug for StoredUnsentTipRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredUnsentTipRecord")
            .field("id", &self.id)
            .field("recipient_pubkey", &self.recipient_pubkey)
            .field("amount_grains", &self.amount_grains)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// Persisted HTLC preimage secret record for cross-federation atomic swaps (`SIP-0002 §7.1`, `P2-3`).
/// Zeroizes `preimage_hex` on drop and redacts it from `Debug` output.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtlcSecretRecord {
    pub htlc_digest_hex: String,
    pub preimage_hex: String,
    #[serde(default)]
    pub fed_id_hex: Option<String>,
    pub amount_grains: u64,
    #[serde(default)]
    pub hash_alg: nostrblue_protocol::scruple_types::HtlcHashAlgorithm,
    #[serde(default)]
    pub memo: String,
    #[serde(default)]
    pub locktime: u64,
    pub created_at: u64,
}

impl Drop for HtlcSecretRecord {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.preimage_hex.zeroize();
    }
}

impl std::fmt::Debug for HtlcSecretRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HtlcSecretRecord")
            .field("htlc_digest_hex", &self.htlc_digest_hex)
            .field("fed_id_hex", &self.fed_id_hex)
            .field("amount_grains", &self.amount_grains)
            .field("hash_alg", &self.hash_alg)
            .field("locktime", &self.locktime)
            .field("preimage_hex", &"<redacted>")
            .finish()
    }
}

/// Encrypted Merchant ScruplePay Store Connector configuration (`P2-2`).
/// Stored strictly inside the encrypted eCash vault — NEVER in plaintext storage or `GlobalStore`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScruplePayMerchantConnectorRecord {
    pub base_url: String,
    pub store_id: String,
    pub api_key: String,
    #[serde(default)]
    pub store_name: Option<String>,
}

impl std::fmt::Debug for ScruplePayMerchantConnectorRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScruplePayMerchantConnectorRecord")
            .field("base_url", &self.base_url)
            .field("store_id", &self.store_id)
            .field("store_name", &self.store_name)
            .field("api_key", &"<redacted>")
            .finish()
    }
}

/// Bounded replay cache entry for recently completed `receive_token` swaps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletedReceiveEntry {
    pub note_id: String,
    pub amount_grains: u64,
    pub completed_at: u64,
}

/// Lightweight persisted eCash activity log entry for `/scruplewallet`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EcashTxRecord {
    pub id: String,
    pub kind: EcashTxKind,
    pub fed_id_hex: String,
    pub amount_grains: u64,
    pub fee_grains: u64,
    pub timestamp: u64,
    #[serde(default)]
    pub memo: String,
    #[serde(default)]
    pub reference: Option<String>,
    /// Optional Nostr hex pubkey of counterparty (populated for `kind:9322` tips).
    #[serde(default)]
    pub counterparty_pubkey: Option<String>,
}

/// Root serializable multi-federation SIP-0002 eCash wallet database.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EcashWalletState {
    pub version: u8,
    pub network: Network,
    pub default_soft_balance_cap_grains: u64,
    pub counters: MonotonicCounterTracker,
    /// Independent monotonic send-secret counters per `(fed_id, tree_id)` for SIP-0002
    /// deterministic `scruple-ecash-send-secret-v1` outgoing token derivation & Outbox restore.
    #[serde(default)]
    pub send_counters: MonotonicCounterTracker,
    pub federations: BTreeMap<String, FederationRecord>,
    pub notes: Vec<EcashNote>,
    #[serde(default)]
    pub pending_mint_quotes: BTreeMap<String, PendingMintQuoteRecord>,
    /// Bounded LRU (<= 64) of recently claimed mint quotes watched for supplemental top-ups (`P1-1`).
    #[serde(default)]
    pub recent_issued_mint_quotes: BTreeMap<String, IssuedMintQuoteRef>,
    #[serde(default)]
    pub pending_sends: BTreeMap<String, PendingSendRecord>,
    #[serde(default)]
    pub pending_melts: BTreeMap<String, PendingMeltRecord>,
    #[serde(default)]
    pub pending_receives: BTreeMap<String, PendingReceiveRecord>,
    #[serde(default)]
    pub mint_claim_counters: BTreeMap<String, u32>,
    /// Claimed incoming nullifiers (`hex32`) for Appendix F tip & receive idempotency.
    #[serde(default)]
    pub claimed_nullifiers: BTreeSet<String>,
    /// Active deterministic SQIsign account-2 index for P2PK / Nostr tip receiving.
    /// Historical indices `0..active_lock_key_index` remain spendable for `pubkey_prev`.
    #[serde(default)]
    pub active_lock_key_index: u32,
    /// Outgoing bearer tokens tracked for status polling, QR re-display, and 1-click reclaim.
    #[serde(default)]
    pub outgoing_tokens: Vec<OutgoingTokenRecord>,
    /// Encrypted B12 recovery snapshots for minted tips awaiting Nostr relay publish (`P1-7`).
    #[serde(default)]
    pub stored_unsent_tips: Vec<StoredUnsentTipRecord>,
    /// Optional encrypted Merchant ScruplePay Store Connector (`P2-2`; secret `api_key` never leaves vault).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scruplepay_merchant_connector: Option<ScruplePayMerchantConnectorRecord>,
    /// Persisted cross-federation HTLC preimage records keyed by `htlc_digest_hex` (`P2-3`).
    #[serde(default)]
    pub htlc_secrets: BTreeMap<String, HtlcSecretRecord>,
    /// Bounded replay cache (`<= 128` entries) keyed by pending receive key.
    #[serde(default)]
    pub completed_receives: BTreeMap<String, CompletedReceiveEntry>,
    /// Bounded recent activity log (newest entries kept up to 250).
    #[serde(default)]
    pub tx_history: Vec<EcashTxRecord>,
    #[serde(default)]
    pub next_local_seq: u64,
    /// Optional SIP-0003 child sub-seed slot index (`>= 1`); `None` for primary / legacy root-seed vaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subseed_index: Option<u32>,
    /// Next sequential SIP-0003 child sub-seed slot to allocate on a primary wallet (`>= 1`).
    #[serde(default = "default_next_subseed_index")]
    pub next_subseed_index: u32,
    /// True after restoring a primary wallet from raw 24 words until the caller explicitly
    /// confirms the starting sub-seed slot (`confirm_next_subseed_index`, SIP-0003 §3.5).
    #[serde(default)]
    pub subseed_index_needs_confirmation: bool,
}

impl EcashWalletState {
    pub fn new(network: Network) -> Self {
        Self {
            version: 1,
            network,
            default_soft_balance_cap_grains: DEFAULT_SOFT_BALANCE_CAP_GRAINS,
            counters: MonotonicCounterTracker::new(),
            send_counters: MonotonicCounterTracker::new(),
            federations: BTreeMap::new(),
            notes: Vec::new(),
            pending_mint_quotes: BTreeMap::new(),
            recent_issued_mint_quotes: BTreeMap::new(),
            pending_sends: BTreeMap::new(),
            pending_melts: BTreeMap::new(),
            pending_receives: BTreeMap::new(),
            mint_claim_counters: BTreeMap::new(),
            claimed_nullifiers: BTreeSet::new(),
            active_lock_key_index: 0,
            outgoing_tokens: Vec::new(),
            stored_unsent_tips: Vec::new(),
            scruplepay_merchant_connector: None,
            htlc_secrets: BTreeMap::new(),
            completed_receives: BTreeMap::new(),
            tx_history: Vec::new(),
            next_local_seq: 1,
            subseed_index: None,
            next_subseed_index: 1,
            subseed_index_needs_confirmation: false,
        }
    }

    pub fn allocate_local_id(&mut self, prefix: &str) -> String {
        let seq = self.next_local_seq;
        self.next_local_seq = self.next_local_seq.saturating_add(1);
        format!("{prefix}_{seq:08x}")
    }

    pub fn push_tx_history(&mut self, record: EcashTxRecord) {
        self.push_tx_history_dedup(record);
    }

    /// Insert or update an activity row by deterministic `id`, keeping newest-first order
    /// bounded to 250 entries so restores never produce duplicate activity entries.
    pub fn push_tx_history_dedup(&mut self, record: EcashTxRecord) {
        self.tx_history.retain(|r| r.id != record.id);
        self.tx_history.insert(0, record);
        self.tx_history
            .sort_by_key(|a| std::cmp::Reverse(a.timestamp));
        if self.tx_history.len() > 250 {
            self.tx_history.truncate(250);
        }
    }

    /// Merge historical Nostr tip activity with 120-second fuzzy deduplication (`P1-6`):
    /// skips inserting if an entry with identical `(kind, fed_id, amount_grains, counterparty)`
    /// already exists within `window_secs` (or identical `id` / `reference`).
    pub fn push_tx_history_fuzzy_dedup(&mut self, record: EcashTxRecord, window_secs: u64) -> bool {
        let duplicate = self.tx_history.iter().any(|existing| {
            if existing.id == record.id {
                return true;
            }
            if record.reference.is_some() && existing.reference == record.reference {
                return true;
            }
            existing.kind == record.kind
                && existing.fed_id_hex.eq_ignore_ascii_case(&record.fed_id_hex)
                && existing.amount_grains == record.amount_grains
                && existing.counterparty_pubkey == record.counterparty_pubkey
                && existing.timestamp.abs_diff(record.timestamp) <= window_secs
        });
        if duplicate {
            return false;
        }
        self.push_tx_history_dedup(record);
        true
    }

    /// Keep ALL unclaimed outgoing tokens plus at most 50 most recent resolved tokens.
    pub fn prune_outgoing_tokens(&mut self) {
        let mut unclaimed = Vec::new();
        let mut resolved = Vec::new();
        for tok in self.outgoing_tokens.drain(..) {
            if tok.status == OutgoingTokenStatus::Unclaimed {
                unclaimed.push(tok);
            } else {
                resolved.push(tok);
            }
        }
        resolved.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        resolved.truncate(50);
        unclaimed.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        self.outgoing_tokens = unclaimed;
        self.outgoing_tokens.extend(resolved);
    }

    /// Keep at most 128 most recent `completed_receives` replay entries.
    pub fn prune_completed_receives(&mut self) {
        if self.completed_receives.len() <= 128 {
            return;
        }
        let mut entries: Vec<(String, CompletedReceiveEntry)> =
            self.completed_receives.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        entries.sort_by_key(|(_, v)| std::cmp::Reverse(v.completed_at));
        entries.truncate(128);
        self.completed_receives = entries.into_iter().collect();
    }

    /// Keep at most 64 most recent `recent_issued_mint_quotes` top-up watch entries.
    pub fn prune_recent_issued_mint_quotes(&mut self) {
        if self.recent_issued_mint_quotes.len() <= 64 {
            return;
        }
        let mut entries: Vec<(String, IssuedMintQuoteRef)> = self
            .recent_issued_mint_quotes
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        entries.sort_by_key(|(_, v)| std::cmp::Reverse(v.issued_at));
        entries.truncate(64);
        self.recent_issued_mint_quotes = entries.into_iter().collect();
    }
}
