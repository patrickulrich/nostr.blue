//! Cross-platform SIP-0002 Post-Quantum Federated Scruple eCash engine.
//!
//! All network I/O, AEAD storage, STARK proving, and timestamps go through
//! injected traits so the exact same state machine runs on Web WASM, Desktop,
//! and FOSS Android.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use rand::rngs::OsRng;
use rand::seq::SliceRandom;
use rand::RngCore;
use scruple_cash_core::{
    compute_commitment, compute_note_id, compute_nullifier,
    derive_multisig_keypair, mnemonic_to_master_seed, parse_mnemonic_24, FederationInfo, FederationStatus, Hash32,
    HintTag, MeltQuote, MeltResponse,
    MerkleRootResponse, MerkleSubtreeResponse, MintQuote,
    MintQuoteState, Network, RecoveryHintEnvelope,
    SwapResponse, MAX_SWAP_INPUTS, PK_LEN,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::crypto_envelope::{load_json_with_backup, seal_json};
use crate::ecash::attest::verify_and_extract_subtree_path;
use crate::ecash::url::{
    canonicalize_guardian_url, validate_untrusted_gateway_url, GatewayUrlPolicy,
};
use crate::ecash::state::{
    EcashNote, EcashNoteState, EcashTxRecord, EcashWalletState,
    FederationRecord, OutgoingTokenStatus,
};
use crate::error::{ScrupleError, ScrupleResult};
use crate::traits::{
    HttpResponse, ScrupleClock, ScrupleStorage, ScrupleTransport, StarkInputWitnessDto, StarkProverBackend,
};
use crate::USER_LOCK_SQISIGN_ACCOUNT;

pub(crate) const STORAGE_DOMAIN_TAG: &str = "ecash_state_v1";
pub(crate) const SUBTREE_BUCKET_HEIGHT: u8 = 10;
pub(crate) const SUBTREE_BUCKET_SIZE: u32 = 1u32 << SUBTREE_BUCKET_HEIGHT;
pub(crate) const SUBTREE_SYNC_MAX_ATTEMPTS: usize = 4;
pub(crate) const CHECKSTATE_PADDING_MULTIPLE: usize = 32;
pub(crate) const RESTORE_PADDING_MULTIPLE: usize = 64;
pub(crate) const MAX_REASONABLE_SWAP_FEE_GRAINS: u64 = 100_000;
pub(crate) const MINT_AUTH_FAILED_CODE: u32 = 1007;
/// Default BIP-39 gap limit for SIP-0002 privacy-preserving `/v1/restore` scans.
pub const DEFAULT_RESTORE_GAP_LIMIT: u32 = 200;

/// SIP-0003 normative constants re-exported from `scruple_cash_core::subseed`.
pub use scruple_cash_core::{
    DOMAIN_SUBSEED, DOMAIN_SUBSEED_TOKEN, SUBSEED_TOKEN_LEN, SUBSEED_TOKEN_PREFIX,
    SUBSEED_TOKEN_VERSION_V1,
};

/// Derive a deterministic 64-byte SIP-0003 child sub-seed from `master_seed` at `subseed_index >= 1`.
///
/// Delegates directly to `scruple_cash_core::subseed::derive_sub_seed` (`BLAKE3_XOF` over
/// `"scruple-subseed-v1" || master_seed_64 || u32_le(subseed_index)`). Slot `0` is hard-rejected.
pub fn derive_sip0003_sub_seed(
    master_seed: &[u8; 64],
    subseed_index: u32,
) -> ScrupleResult<Zeroizing<[u8; 64]>> {
    let out = scruple_cash_core::subseed::derive_sub_seed(master_seed, subseed_index)
        .map_err(|e| ScrupleError::InvalidArgument(e.to_string()))?;
    if out.iter().all(|&b| b == 0) {
        return Err(ScrupleError::InvalidArgument(
            "derived SIP-0003 sub-seed cannot be all zeros".into(),
        ));
    }
    Ok(out)
}

/// Encode `(subseed_index, sub_seed)` into the canonical 105-character SIP-0003 §3.4 `xslsubA...`
/// portable envelope (`version || u32_le(subseed_index) || sub_seed_64 || blake3_checksum_4`).
///
/// Delegates directly to `scruple_cash_core::subseed::encode_sub_seed_token`.
pub fn encode_sip0003_sub_seed_token(
    subseed_index: u32,
    sub_seed: &[u8; 64],
) -> ScrupleResult<Zeroizing<String>> {
    scruple_cash_core::subseed::encode_sub_seed_token(subseed_index, sub_seed)
        .map_err(|e| ScrupleError::InvalidArgument(e.to_string()))
}

/// Strictly decode and verify a 105-character SIP-0003 §3.4 `xslsubA...` portable sub-seed
/// envelope, returning `(subseed_index, sub_seed_64)`.
///
/// Delegates directly to `scruple_cash_core::subseed::decode_sub_seed_token`, which enforces
/// strict no-whitespace, exact 105-char unpadded canonical base64url, and BLAKE3 checksum
/// verification strictly BEFORE checking version, index, or seed bytes.
pub fn decode_sip0003_sub_seed_token(token: &str) -> ScrupleResult<(u32, Zeroizing<[u8; 64]>)> {
    let decoded = scruple_cash_core::subseed::decode_sub_seed_token(token)
        .map_err(|e| ScrupleError::InvalidArgument(e.to_string()))?;
    Ok((decoded.subseed_index, Zeroizing::new(decoded.sub_seed)))
}

/// Convenience helper deriving `sub_seed_64` at `subseed_index >= 1` and encoding its
/// portable 105-character `xslsubA...` envelope in one step.
pub fn derive_sip0003_sub_seed_token(
    master_seed: &[u8; 64],
    subseed_index: u32,
) -> ScrupleResult<Zeroizing<String>> {
    let sub = derive_sip0003_sub_seed(master_seed, subseed_index)?;
    encode_sip0003_sub_seed_token(subseed_index, &sub)
}

/// SIP-0002 normative domain separator for deterministic outgoing send-note secrets.
///
/// Distinct from `"scruple-ecash-secret-v1"` (owned change/mint/receive notes) so full
/// BIP-39 restore can recover unclaimed outgoing bearer tokens strictly into the Outbox
/// without ever colliding with spendable owned notes.
pub const DOMAIN_SEND_SECRET: &[u8] = b"scruple-ecash-send-secret-v1";

/// Deterministically derive a 32-byte outgoing send-note `secret_i` from the 64-byte BIP-39
/// master seed per SIP-0002:
///
/// `send_secret_i = BLAKE3("scruple-ecash-send-secret-v1" || master_seed_64 || fed_id_32 || u32_le(tree_id) || u32_le(send_counter))`
pub fn derive_send_note_secret(
    master_seed: &[u8; 64],
    fed_id: &Hash32,
    tree_id: u32,
    send_counter: u32,
) -> Zeroizing<Hash32> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(DOMAIN_SEND_SECRET);
    hasher.update(master_seed);
    hasher.update(fed_id);
    hasher.update(&tree_id.to_le_bytes());
    hasher.update(&send_counter.to_le_bytes());
    Zeroizing::new(*hasher.finalize().as_bytes())
}

/// Maximum sendable / withdrawable estimate accounting for STARK input limits & auto-consolidation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaxAmountQuote {
    pub max_grains: u64,
    pub estimated_fee_grains: u64,
    pub requires_consolidation: bool,
    pub consolidation_steps: usize,
}

#[derive(Debug, Deserialize)]
struct GatewayErrorBody {
    code: u32,
    detail: String,
}

/// Summary of wallet balances & custody policy for one joined federation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationBalance {
    pub federation_id: String,
    pub network: Network,
    pub unspent_grains: u64,
    pub pending_send_grains: u64,
    pub pending_melt_grains: u64,
    pub soft_balance_cap_grains: u64,
    pub unspent_note_count: usize,
    pub retired_tree_note_count: usize,
    pub retired_tree_grains: u64,
    pub guardian_urls: Vec<String>,
    pub cors_proxy_url: Option<String>,
    pub swap_fee_grains: u64,
    pub status: FederationStatus,
    pub custody_threshold: u16,
    pub custody_guardians_total: u16,
    pub active_tree_id: u32,
    pub retired_tree_count: usize,
    pub earliest_retired_sunset_unix: Option<u64>,
    pub min_mint_grains: u64,
    pub max_mint_grains: u64,
    pub min_melt_grains: u64,
    pub max_melt_grains: u64,
    pub standard_confirmations: u64,
    pub needs_consolidation: bool,
    /// Sum of the top 4 unspent notes on the active tree (single-swap 4-input STARK cap, `P3-4`).
    #[serde(default)]
    pub max_single_send_grains: u64,
    /// Quorum-agreed supported lock descriptor tags (e.g. `[0x01, 0x02]` or `[0x01, 0x02, 0x03]`).
    #[serde(default)]
    pub supported_lock_tags: Vec<u8>,
    /// Whether a quorum of guardians advertise `htlc_preimage_disclosure` on `/v1/checkstate`.
    #[serde(default)]
    pub htlc_preimage_disclosure: bool,
    /// Latest ML-DSA-65 attested federation epoch timestamp (`0` if not yet synced).
    #[serde(default)]
    pub synced_epoch_timestamp: u64,
}

/// Result of creating an outgoing `scashA...` bearer or P2PK token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendResult {
    pub token: String,
    pub amount_grains: u64,
    pub fee_grains: u64,
    pub change_grains: u64,
    pub fed_id_hex: String,
    /// Locally tracked outgoing bearer record ID (`OutgoingTokenRecord.id`), when tracked in Outbox.
    #[serde(default)]
    pub outgoing_id: Option<String>,
    pub swap: SwapResponse,
}

/// Result of submitting an eCash -> L1 melt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeltSubmission {
    pub quote: MeltQuote,
    pub response: MeltResponse,
    pub melt_amount_grains: u64,
    pub fee_reserve_grains: u64,
    pub change_grains: u64,
}

/// Internal lock-spending mode for `receive_tokens_internal` (`P2-3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReceiveLockMode {
    Plain,
    P2pkRefund,
    HtlcClaim(Hash32),
    HtlcRefund,
}

/// Optional Nostr tip metadata threaded into `receive_token*` so claiming a `kind:9322`
/// tip writes ONE authoritative Activity record (net amount + actual swap fee + sender +
/// comment) instead of duplicating `"rx:<req_id>"` and `"tip_rx:<event_id>"` (`P1-7`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TipActivityContext {
    pub event_id: String,
    pub sender_pubkey: String,
    pub comment: String,
    pub created_at: u64,
}

/// Structured result of receiving an incoming `scashA...` token.
///
/// Settlement callers (e.g. Marketplace orders) MUST assert `!already_claimed_previously`
/// so a buyer cannot replay an already-swapped token across multiple orders!
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiveOutcome {
    pub note: EcashNote,
    pub already_claimed_previously: bool,
    /// Aggregate freshly claimed grains across all chunks (0 when `already_claimed_previously`).
    #[serde(default)]
    pub total_received_grains: u64,
    /// True if a multi-chunk token mixed already-claimed notes with fresh notes.
    #[serde(default)]
    pub partial_replay_detected: bool,
}

/// Optional filtering controls for [`ScrupleEcashEngine::recover_pending_with_options`].
#[derive(Debug, Clone, Default)]
pub struct RecoveryOptions {
    /// Mint quote IDs that previously failed with terminal owner-auth errors and should be skipped.
    pub skip_mint_quote_ids: BTreeSet<String>,
    /// When `Some`, only mint quotes inside this set are polled (fast periodic tick mode).
    pub active_watch_quote_ids: Option<BTreeSet<String>>,
}

/// Summary returned by [`ScrupleEcashEngine::recover_pending`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecoverySummary {
    pub recovered_sends: Vec<SendResult>,
    pub recovered_mints: Vec<String>,
    /// `(quote_id, actual_minted_note_grains)` for accurate overpay/underpay deposit tracking.
    #[serde(default)]
    pub recovered_mint_amounts: Vec<(String, u64)>,
    pub recovered_receives: Vec<String>,
    pub recovered_melts: Vec<String>,
    pub errors: Vec<String>,
    /// Structured mint-claim errors `(quote_id, fed_id_hex, err)` for terminal owner-auth tracking.
    #[serde(skip)]
    pub blocked_mint_failures: Vec<(String, String, ScrupleError)>,
}

/// Summary returned by [`ScrupleEcashEngine::restore_federation`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreSummary {
    pub federation_id: String,
    pub trees_scanned: Vec<u32>,
    pub total_hints_found: usize,
    pub unspent_notes_restored: usize,
    pub restored_balance_grains: u64,
    /// Number of unclaimed outgoing bearer sends recovered into Outbox (`M-4`).
    #[serde(default)]
    pub unclaimed_sent_tokens_restored: usize,
    /// Total grains across recovered unclaimed outgoing bearer sends (`M-4`).
    #[serde(default)]
    pub unclaimed_sent_grains: u64,
    pub next_counters: BTreeMap<u32, u32>,
}

pub(crate) struct DerivedHdOutput {
    pub(crate) secret: Zeroizing<Hash32>,
    pub(crate) note_id: Hash32,
    pub(crate) commitment: Hash32,
    pub(crate) recovery_hint: RecoveryHintEnvelope,
}

/// Cross-platform SIP-0002 post-quantum eCash engine.
pub struct ScrupleEcashEngine<T, S, P, C> {
    pub(crate) transport: Arc<T>,
    pub(crate) storage: Arc<S>,
    pub(crate) prover: Arc<P>,
    pub(crate) clock: Arc<C>,
    pub(crate) storage_key: String,
    pub(crate) master_seed: Zeroizing<[u8; 64]>,
    pub(crate) subseed_index: Option<u32>,
    pub(crate) user_lock_pk: [u8; PK_LEN],
    pub(crate) user_lock_sk: Zeroizing<Vec<u8>>,
    pub(crate) guardian_cursor: AtomicUsize,
    pub(crate) default_cors_proxy_url: Option<String>,
    pub(crate) allow_onion_http: bool,
    pub(crate) had_existing_vault: bool,
    /// Bounded in-memory cache of active unpaid melt quotes keyed by
    /// `(fed_id, addr_ver, addr_hash, amount_grains, speed_tag)` so retries reuse
    /// existing unpaid quotes without hitting Mint Round-4 per-address unpaid quote caps.
    pub(crate) cached_unpaid_melt_quotes: BTreeMap<(Hash32, u8, Hash32, u64, u8), MeltQuote>,
    pub(crate) state: EcashWalletState,
}

impl<T, S, P, C> ScrupleEcashEngine<T, S, P, C>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    P: StarkProverBackend,
    C: ScrupleClock,
{
    /// Open or initialize the encrypted SIP-0002 eCash engine from a 24-word BIP-39 phrase
    /// (primary / legacy root seed, `subseed_index = None`).
    pub async fn open_from_mnemonic(
        mnemonic_phrase: &str,
        network: Network,
        storage_key: String,
        transport: Arc<T>,
        storage: Arc<S>,
        prover: Arc<P>,
        clock: Arc<C>,
    ) -> ScrupleResult<Self> {
        Self::open_from_mnemonic_with_subseed(
            mnemonic_phrase,
            None,
            network,
            storage_key,
            transport,
            storage,
            prover,
            clock,
        )
        .await
    }

    /// Open or initialize the encrypted SIP-0002 eCash engine from a 24-word BIP-39 phrase,
    /// optionally isolating all HD note/send/mint-claim/lock spaces onto a deterministic
    /// SIP-0003 (`scruple-subseed-v1`) child slot `subseed_index >= 1`.
    #[allow(clippy::too_many_arguments)]
    pub async fn open_from_mnemonic_with_subseed(
        mnemonic_phrase: &str,
        subseed_index: Option<u32>,
        network: Network,
        storage_key: String,
        transport: Arc<T>,
        storage: Arc<S>,
        prover: Arc<P>,
        clock: Arc<C>,
    ) -> ScrupleResult<Self> {
        let mnemonic = parse_mnemonic_24(mnemonic_phrase)
            .map_err(|e| ScrupleError::InvalidArgument(format!("24-word mnemonic required: {e}")))?;
        let root_seed = mnemonic_to_master_seed(&mnemonic, "");
        let active_seed = match subseed_index {
            Some(idx) => derive_sip0003_sub_seed(&root_seed, idx)?,
            None => root_seed,
        };
        Self::open_from_seed_material(
            active_seed,
            subseed_index,
            network,
            storage_key,
            transport,
            storage,
            prover,
            clock,
        )
        .await
    }

    /// Open or initialize an isolated SIP-0003 sub-seed eCash engine directly from a portable
    /// 105-character `xslsubA...` envelope (no 24-word master mnemonic required or stored).
    pub async fn open_from_sub_seed_token(
        subseed_token: &str,
        network: Network,
        storage_key: String,
        transport: Arc<T>,
        storage: Arc<S>,
        prover: Arc<P>,
        clock: Arc<C>,
    ) -> ScrupleResult<Self> {
        let (subseed_index, sub_seed) = decode_sip0003_sub_seed_token(subseed_token)?;
        Self::open_from_seed_material(
            sub_seed,
            Some(subseed_index),
            network,
            storage_key,
            transport,
            storage,
            prover,
            clock,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn open_from_seed_material(
        master_seed: Zeroizing<[u8; 64]>,
        subseed_index: Option<u32>,
        network: Network,
        storage_key: String,
        transport: Arc<T>,
        storage: Arc<S>,
        prover: Arc<P>,
        clock: Arc<C>,
    ) -> ScrupleResult<Self> {
        if let Some(0) = subseed_index {
            return Err(ScrupleError::InvalidArgument(
                "SIP-0003 subseed_index must be >= 1".into(),
            ));
        }
        let (state, had_existing_vault) = match load_json_with_backup::<EcashWalletState, _>(
            storage.as_ref(),
            &storage_key,
            &master_seed,
            STORAGE_DOMAIN_TAG,
        )
        .await?
        {
            Some(mut loaded) => {
                if loaded.network != network {
                    return Err(ScrupleError::NetworkMismatch {
                        expected: network.to_string(),
                        actual: loaded.network.to_string(),
                    });
                }
                if loaded.subseed_index != subseed_index {
                    return Err(ScrupleError::InvalidArgument(format!(
                        "vault SIP-0003 subseed_index mismatch: stored {:?}, requested {:?}",
                        loaded.subseed_index, subseed_index
                    )));
                }
                if loaded.next_subseed_index == 0 {
                    loaded.next_subseed_index = 1;
                }
                (loaded, true)
            }
            None => {
                let mut fresh = EcashWalletState::new(network);
                fresh.subseed_index = subseed_index;
                (fresh, false)
            }
        };
        let (user_lock_pk, user_lock_sk) = derive_multisig_keypair(
            &master_seed,
            USER_LOCK_SQISIGN_ACCOUNT,
            state.active_lock_key_index,
        );

        Ok(Self {
            transport,
            storage,
            prover,
            clock,
            storage_key,
            master_seed,
            subseed_index,
            user_lock_pk,
            user_lock_sk,
            guardian_cursor: AtomicUsize::new(0),
            default_cors_proxy_url: None,
            allow_onion_http: false,
            had_existing_vault,
            cached_unpaid_melt_quotes: BTreeMap::new(),
            state,
        })
    }

    /// Returns `true` when this engine runs on an isolated SIP-0003 child sub-seed (`>= 1`).
    pub fn is_sub_seed(&self) -> bool {
        self.subseed_index.is_some()
    }

    /// Returns the SIP-0003 child slot index (`Some(idx >= 1)`) or `None` for primary root wallets.
    pub fn subseed_index(&self) -> Option<u32> {
        self.subseed_index
    }

    /// Returns the encrypted vault storage key backing this engine.
    pub fn storage_key(&self) -> &str {
        &self.storage_key
    }

    /// Derive a SIP-0003 `xslsubA...` envelope at explicit `index >= 1` from a primary wallet.
    /// Hard-refuses nested sub-seed derivation on sub-seed wallets (SIP-0003 §3.5).
    pub fn derive_sub_seed_token(&self, index: u32) -> ScrupleResult<Zeroizing<String>> {
        if self.is_sub_seed() {
            return Err(ScrupleError::InvalidArgument(
                "nested SIP-0003 sub-seed derivation is forbidden on sub-seed wallets".into(),
            ));
        }
        derive_sip0003_sub_seed_token(&self.master_seed, index)
    }

    /// Derive a SIP-0003 `xslsubA...` envelope at explicit `index >= 1` from a primary wallet,
    /// advancing and persisting `next_subseed_index` monotonically past `index` so later
    /// sequential allocations never collide with manually derived slots.
    pub async fn derive_sub_seed_token_and_advance(
        &mut self,
        index: u32,
    ) -> ScrupleResult<Zeroizing<String>> {
        let token = self.derive_sub_seed_token(index)?;
        let next = index.saturating_add(1);
        if self.state.next_subseed_index < next {
            self.state.next_subseed_index = next;
            self.save().await?;
        }
        Ok(token)
    }

    /// Re-export the active SIP-0003 sub-seed compartment's own `xslsubA...` envelope so the
    /// user can back up an isolated compartment without exposing the 24-word Root Funding Key.
    /// Refused on the primary Root wallet (use `derive_sub_seed_token` there).
    pub fn export_active_sub_seed_token(&self) -> ScrupleResult<(u32, Zeroizing<String>)> {
        let Some(idx) = self.subseed_index else {
            return Err(ScrupleError::InvalidArgument(
                "export_active_sub_seed_token is only valid on a SIP-0003 sub-seed compartment; derive a child slot from the Root wallet instead"
                    .into(),
            ));
        };
        let token = encode_sip0003_sub_seed_token(idx, &self.master_seed)?;
        Ok((idx, token))
    }

    /// Allocate the next sequential SIP-0003 sub-seed slot (`1, 2, ...`) on a primary wallet,
    /// persisting `next_subseed_index` before returning `(slot_index, xslsubA...)`.
    pub async fn allocate_next_sub_seed_token(&mut self) -> ScrupleResult<(u32, Zeroizing<String>)> {
        if self.is_sub_seed() {
            return Err(ScrupleError::InvalidArgument(
                "nested SIP-0003 sub-seed allocation is forbidden on sub-seed wallets".into(),
            ));
        }
        if self.state.subseed_index_needs_confirmation {
            return Err(ScrupleError::InvalidArgument(
                "restored primary wallet must call confirm_next_subseed_index before sequential sub-seed allocation"
                    .into(),
            ));
        }
        let idx = self.state.next_subseed_index.max(1);
        let next = idx.checked_add(1).ok_or_else(|| {
            ScrupleError::InvalidArgument("SIP-0003 next_subseed_index overflow".into())
        })?;
        let token = derive_sip0003_sub_seed_token(&self.master_seed, idx)?;
        self.state.next_subseed_index = next;
        self.save().await?;
        Ok((idx, token))
    }

    /// Explicitly confirm the starting SIP-0003 `next_subseed_index` after restoring a primary
    /// wallet from 24 words (monotonically raising `next_subseed_index` and clearing the restore gate).
    pub async fn confirm_next_subseed_index(&mut self, next_index: u32) -> ScrupleResult<()> {
        if self.is_sub_seed() {
            return Err(ScrupleError::InvalidArgument(
                "confirm_next_subseed_index is only valid on primary mnemonic-backed wallets"
                    .into(),
            ));
        }
        if next_index == 0 {
            return Err(ScrupleError::InvalidArgument(
                "SIP-0003 next_subseed_index must be >= 1".into(),
            ));
        }
        if self.state.next_subseed_index < next_index {
            self.state.next_subseed_index = next_index;
        }
        self.state.subseed_index_needs_confirmation = false;
        self.save().await
    }

    /// Mark a freshly restored primary wallet as requiring explicit `confirm_next_subseed_index`
    /// before allocating new sequential sub-seed slots (SIP-0003 §3.5).
    pub async fn mark_subseed_index_needs_confirmation(&mut self) -> ScrupleResult<()> {
        if !self.is_sub_seed() && !self.state.subseed_index_needs_confirmation {
            self.state.subseed_index_needs_confirmation = true;
            self.save().await?;
        }
        Ok(())
    }

    /// Control whether `http://*.onion` guardian URLs are permitted (must ONLY be enabled when
    /// a Tor/SOCKS5 proxy is actively configured on the platform HTTP client).
    pub fn set_allow_onion_http(&mut self, allow: bool) {
        self.allow_onion_http = allow;
    }

    /// Whether an existing local encrypted vault blob was loaded during `open_from_mnemonic`.
    /// When `false`, callers on multi-device synced accounts MUST probe counters / restore
    /// before deriving fresh notes to avoid HD counter collisions.
    pub fn had_existing_vault(&self) -> bool {
        self.had_existing_vault
    }

    /// Reload encrypted state from storage (used for Web WASM multi-tab reload-before-mutate).
    pub async fn reload_from_storage(&mut self) -> ScrupleResult<bool> {
        let Some(loaded) = load_json_with_backup::<EcashWalletState, _>(
            self.storage.as_ref(),
            &self.storage_key,
            &self.master_seed,
            STORAGE_DOMAIN_TAG,
        )
        .await?
        else {
            return Ok(false);
        };
        if loaded.network != self.state.network {
            return Err(ScrupleError::NetworkMismatch {
                expected: self.state.network.to_string(),
                actual: loaded.network.to_string(),
            });
        }
        if loaded.subseed_index != self.subseed_index {
            return Err(ScrupleError::InvalidArgument(format!(
                "reloaded vault SIP-0003 subseed_index mismatch: stored {:?}, active {:?}",
                loaded.subseed_index, self.subseed_index
            )));
        }
        let lock_idx_changed = loaded.active_lock_key_index != self.state.active_lock_key_index;
        self.state = loaded;
        self.had_existing_vault = true;
        if lock_idx_changed {
            let (pk, sk) = derive_multisig_keypair(
                &self.master_seed,
                USER_LOCK_SQISIGN_ACCOUNT,
                self.state.active_lock_key_index,
            );
            self.user_lock_pk = pk;
            self.user_lock_sk = sk;
        }
        Ok(true)
    }

    /// Snapshot all per-`(fed_id, tree_id)` HD note derivation counter high-water marks
    /// (`"{fed_id_hex}:{tree_id}" -> next_counter`) for encrypted NIP-78 cross-device sync.
    pub fn ecash_counter_hwms(&self) -> BTreeMap<String, u32> {
        let mut out = BTreeMap::new();
        // Extract all entries tracked inside `MonotonicCounterTracker` via its canonical serde form.
        if let Ok(serde_json::Value::Object(root)) = serde_json::to_value(&self.state.counters)
            && let Some(serde_json::Value::Object(map)) = root.get("next_counters")
        {
            for (k, v) in map {
                if let Some(n) = v.as_u64().and_then(|u| u32::try_from(u).ok())
                    && n > 0
                {
                    out.insert(k.clone(), n);
                }
            }
        }
        // Also ensure every known joined federation tree is checked directly via `peek`.
        for rec in self.state.federations.values() {
            let fid = rec.info.federation_id;
            let fid_hex = hex::encode(fid);
            for tree_id in std::iter::once(rec.info.trees.active_tree_id)
                .chain(rec.info.trees.retired_trees.iter().map(|t| t.tree_id))
            {
                let cur = self.state.counters.peek(&fid, tree_id);
                if cur > 0 {
                    let key = format!("{fid_hex}:{tree_id}");
                    out.entry(key)
                        .and_modify(|e| *e = (*e).max(cur))
                        .or_insert(cur);
                }
            }
        }
        out
    }

    /// Merge historical Nostr tip activity with 120s fuzzy deduplication (`P1-6`).
    pub async fn merge_historical_tip_activity(
        &mut self,
        records: Vec<EcashTxRecord>,
    ) -> ScrupleResult<usize> {
        let mut inserted = 0usize;
        for rec in records {
            if self.state.push_tx_history_fuzzy_dedup(rec, 120) {
                inserted += 1;
            }
        }
        if inserted > 0 {
            self.save().await?;
        }
        Ok(inserted)
    }

    /// Read all encrypted B12 stranded unsent tips held inside this vault (`P1-7`).
    pub fn stored_unsent_tips(&self) -> &[crate::ecash::state::StoredUnsentTipRecord] {
        &self.state.stored_unsent_tips
    }

    /// Insert or update an encrypted B12 stranded unsent tip inside the vault.
    pub async fn upsert_stored_unsent_tip(
        &mut self,
        tip: crate::ecash::state::StoredUnsentTipRecord,
    ) -> ScrupleResult<()> {
        if let Some(existing) = self
            .state
            .stored_unsent_tips
            .iter_mut()
            .find(|t| t.id == tip.id)
        {
            *existing = tip;
        } else {
            self.state.stored_unsent_tips.push(tip);
            if self.state.stored_unsent_tips.len() > 100 {
                let drop_n = self.state.stored_unsent_tips.len() - 100;
                self.state.stored_unsent_tips.drain(0..drop_n);
            }
        }
        self.save().await
    }

    /// Remove an encrypted B12 stranded unsent tip by `id` and persist.
    pub async fn remove_stored_unsent_tip(&mut self, id: &str) -> ScrupleResult<bool> {
        let before = self.state.stored_unsent_tips.len();
        self.state.stored_unsent_tips.retain(|t| t.id != id);
        if self.state.stored_unsent_tips.len() != before {
            self.save().await?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Migrate legacy plaintext unsent tips into the encrypted eCash vault once on open (`P1-7`).
    pub async fn migrate_legacy_unsent_tips(
        &mut self,
        legacy: Vec<crate::ecash::state::StoredUnsentTipRecord>,
    ) -> ScrupleResult<usize> {
        let mut added = 0usize;
        for tip in legacy {
            if !self.state.stored_unsent_tips.iter().any(|t| t.id == tip.id) {
                self.state.stored_unsent_tips.push(tip);
                added += 1;
            }
        }
        if added > 0 {
            self.save().await?;
        }
        Ok(added)
    }

    /// Read the optional encrypted Merchant ScruplePay Connector inside this vault (`P2-2`).
    pub fn scruplepay_merchant_connector(
        &self,
    ) -> Option<&crate::ecash::state::ScruplePayMerchantConnectorRecord> {
        self.state.scruplepay_merchant_connector.as_ref()
    }

    /// Persist or clear the encrypted Merchant ScruplePay Connector inside this vault (`P2-2`).
    pub async fn set_scruplepay_merchant_connector(
        &mut self,
        connector: Option<crate::ecash::state::ScruplePayMerchantConnectorRecord>,
    ) -> ScrupleResult<()> {
        self.state.scruplepay_merchant_connector = connector;
        self.save().await
    }

    /// Snapshot all per-federation mint-claim SQIsign HD counter high-water marks.
    pub fn mint_claim_counter_hwms(&self) -> BTreeMap<String, u32> {
        self.state
            .mint_claim_counters
            .iter()
            .filter(|&(_, &v)| v > 0)
            .map(|(k, &v)| (k.clone(), v))
            .collect()
    }

    /// Advance local eCash & mint-claim counters monotonically to at least the supplied
    /// high-water marks (never moving backward). Returns `true` if any local counter increased.
    pub async fn apply_counter_hwms(
        &mut self,
        ecash_hwms: &BTreeMap<String, u32>,
        mint_claim_hwms: &BTreeMap<String, u32>,
    ) -> ScrupleResult<bool> {
        let mut changed = false;
        for (key, &hwm) in ecash_hwms {
            let Some((fed_hex, tree_str)) = key.split_once(':') else {
                continue;
            };
            let Ok(tree_id) = tree_str.parse::<u32>() else {
                continue;
            };
            let Ok(bytes) = hex::decode(fed_hex.trim()) else {
                continue;
            };
            let Ok(fed_id): Result<Hash32, _> = bytes.try_into() else {
                continue;
            };
            if self.state.counters.peek(&fed_id, tree_id) < hwm {
                self.state.counters.advance_to_at_least(&fed_id, tree_id, hwm);
                changed = true;
            }
        }
        for (fed_hex, &hwm) in mint_claim_hwms {
            let norm = fed_hex.trim().to_ascii_lowercase();
            if norm.len() != 64 || hex::decode(&norm).is_err() {
                continue;
            }
            let entry = self.state.mint_claim_counters.entry(norm).or_insert(0);
            if *entry < hwm {
                *entry = hwm;
                changed = true;
            }
        }
        if changed {
            self.save().await?;
        }
        Ok(changed)
    }

    pub fn network(&self) -> Network {
        self.state.network
    }

    pub fn state(&self) -> &EcashWalletState {
        &self.state
    }

    /// 83-byte deterministic SQIsign Level 1 public key (`166` lowercase hex chars)
    /// advertised in `kind:10022` `["pubkey", "..."]` for P2PK Nostr tips.
    pub fn user_lock_pubkey_hex(&self) -> String {
        hex::encode(self.user_lock_pk)
    }

    /// Return all deterministic SQIsign lock pubkeys owned by this wallet (`0..=active_lock_key_index`),
    /// with index `active_lock_key_index` last. Historical keys (`0..active`) remain spendable
    /// and are advertised in `kind:10022` `pubkey_prev` tags.
    pub fn all_user_lock_pubkeys_hex(&self) -> Vec<String> {
        (0..=self.state.active_lock_key_index)
            .map(|idx| {
                let (pk, _) =
                    derive_multisig_keypair(&self.master_seed, USER_LOCK_SQISIGN_ACCOUNT, idx);
                hex::encode(pk)
            })
            .collect()
    }

    /// Resolve the SQIsign secret key for any owned lock pubkey (`0..=active_lock_key_index`).
    pub(crate) fn find_user_lock_sk(&self, pk: &[u8; PK_LEN]) -> Option<Zeroizing<Vec<u8>>> {
        if *pk == self.user_lock_pk {
            return Some(self.user_lock_sk.clone());
        }
        for idx in 0..self.state.active_lock_key_index {
            let (cand_pk, cand_sk) =
                derive_multisig_keypair(&self.master_seed, USER_LOCK_SQISIGN_ACCOUNT, idx);
            if cand_pk == *pk {
                return Some(cand_sk);
            }
        }
        None
    }

    /// Rotate the active SQIsign tip receiving lock key to the next deterministic index,
    /// returning `(new_active_pk_hex, previous_pks_hex)` so callers can republish `kind:10022`
    /// with full `pubkey_prev` preservation.
    pub async fn rotate_tip_lock_key(&mut self) -> ScrupleResult<(String, Vec<String>)> {
        let next_idx = self
            .state
            .active_lock_key_index
            .checked_add(1)
            .ok_or_else(|| ScrupleError::InvalidArgument("lock key index overflow".into()))?;
        let mut prev_pks = Vec::new();
        for idx in 0..next_idx {
            let (pk, _) =
                derive_multisig_keypair(&self.master_seed, USER_LOCK_SQISIGN_ACCOUNT, idx);
            prev_pks.push(hex::encode(pk));
        }
        let (new_pk, new_sk) =
            derive_multisig_keypair(&self.master_seed, USER_LOCK_SQISIGN_ACCOUNT, next_idx);
        self.state.active_lock_key_index = next_idx;
        self.user_lock_pk = new_pk;
        self.user_lock_sk = new_sk;
        self.save().await?;
        Ok((hex::encode(new_pk), prev_pks))
    }

    /// Record a counterparty-enriched activity row (deduplicated by deterministic `id`).
    pub async fn record_activity_dedup(&mut self, record: EcashTxRecord) -> ScrupleResult<()> {
        self.state.push_tx_history_dedup(record);
        self.save().await
    }

    /// Persist encrypted wallet state via [`ScrupleStorage`].
    pub async fn save(&self) -> ScrupleResult<()> {
        let blob = seal_json(&self.master_seed, STORAGE_DOMAIN_TAG, &self.state)?;
        self.storage.save_blob(&self.storage_key, &blob).await
    }

    /// Total spendable eCash balance across all joined federations (grains).
    pub fn total_balance_grains(&self) -> u64 {
        self.state
            .notes
            .iter()
            .filter(|n| n.state == EcashNoteState::Unspent)
            .fold(0u64, |acc, n| acc.saturating_add(n.amount))
    }

    /// Total unspent eCash balance on one federation (grains).
    pub fn balance_for_federation(&self, fed_id: &Hash32) -> u64 {
        self.state
            .notes
            .iter()
            .filter(|n| n.fed_id == *fed_id && n.state == EcashNoteState::Unspent)
            .fold(0u64, |acc, n| acc.saturating_add(n.amount))
    }

    /// Return balance summaries for every joined federation.
    pub fn balances(&self) -> Vec<FederationBalance> {
        self.state
            .federations
            .iter()
            .map(|(fed_hex, rec)| {
                let retired_ids: BTreeSet<u32> = rec
                    .info
                    .trees
                    .retired_trees
                    .iter()
                    .map(|t| t.tree_id)
                    .collect();
                let mut unspent_grains = 0u64;
                let mut pending_send_grains = 0u64;
                let mut pending_melt_grains = 0u64;
                let mut unspent_note_count = 0usize;
                let mut retired_tree_note_count = 0usize;
                let mut retired_tree_grains = 0u64;
                let mut active_amounts: Vec<u64> = Vec::new();
                for n in &self.state.notes {
                    if n.fed_id != rec.info.federation_id {
                        continue;
                    }
                    match n.state {
                        EcashNoteState::Unspent => {
                            unspent_grains = unspent_grains.saturating_add(n.amount);
                            unspent_note_count += 1;
                            if retired_ids.contains(&n.tree_id) {
                                retired_tree_note_count += 1;
                                retired_tree_grains = retired_tree_grains.saturating_add(n.amount);
                            } else if n.tree_id == rec.info.trees.active_tree_id {
                                active_amounts.push(n.amount);
                            }
                        }
                        EcashNoteState::PendingSend { .. } => {
                            pending_send_grains = pending_send_grains.saturating_add(n.amount);
                        }
                        EcashNoteState::PendingMelt { .. } => {
                            pending_melt_grains = pending_melt_grains.saturating_add(n.amount);
                        }
                        EcashNoteState::Spent => {}
                    }
                }
                active_amounts.sort_unstable_by(|a, b| b.cmp(a));
                let max_single_send_grains: u64 = active_amounts
                    .iter()
                    .take(MAX_SWAP_INPUTS)
                    .fold(0u64, |acc, &a| acc.saturating_add(a));
                let earliest_retired_sunset_unix = rec
                    .info
                    .trees
                    .retired_trees
                    .iter()
                    .map(|t| t.sunset_unix)
                    .filter(|&s| s > 0)
                    .min();
                let needs_consolidation =
                    unspent_note_count > MAX_SWAP_INPUTS || retired_tree_note_count > 0;
                FederationBalance {
                    federation_id: fed_hex.clone(),
                    network: rec.info.network,
                    unspent_grains,
                    pending_send_grains,
                    pending_melt_grains,
                    soft_balance_cap_grains: rec.soft_balance_cap_grains,
                    unspent_note_count,
                    retired_tree_note_count,
                    retired_tree_grains,
                    guardian_urls: rec.guardian_urls.clone(),
                    cors_proxy_url: rec.cors_proxy_url.clone(),
                    swap_fee_grains: rec.info.fees.swap_fee_grains,
                    status: rec.info.status,
                    custody_threshold: u16::from(rec.info.custody.threshold),
                    custody_guardians_total: u16::from(rec.info.custody.guardians_total),
                    active_tree_id: rec.info.trees.active_tree_id,
                    retired_tree_count: rec.info.trees.retired_trees.len(),
                    earliest_retired_sunset_unix,
                    min_mint_grains: rec.info.limits.min_mint_grains,
                    max_mint_grains: rec.info.limits.max_mint_grains,
                    min_melt_grains: rec.info.limits.min_melt_grains,
                    max_melt_grains: rec.info.limits.max_melt_grains,
                    standard_confirmations: rec.info.l1_policy.standard_confirmations,
                    needs_consolidation,
                    max_single_send_grains,
                    supported_lock_tags: rec.info.effective_supported_lock_tags(),
                    htlc_preimage_disclosure: rec.info.htlc_preimage_disclosure,
                    // Strictly expose ML-DSA-65 BFT-attested epoch time (never mix in unattested `/v1/info`).
                    synced_epoch_timestamp: rec.last_attested_epoch_timestamp,
                }
            })
            .collect()
    }

    pub(crate) fn validate_cors_proxy_url(&self, raw: &str) -> ScrupleResult<String> {
        let policy = GatewayUrlPolicy {
            allow_onion_http: false,
            allow_loopback_http: self.state.network != Network::Mainnet,
        };
        validate_untrusted_gateway_url(raw, policy)
    }

    /// Set or clear the optional Web WASM global default CORS proxy prefix.
    /// Validated strictly against SSRF/HTTPS rules and ALWAYS ignored on native platforms.
    pub fn set_default_cors_proxy(&mut self, cors_proxy_url: Option<String>) -> ScrupleResult<()> {
        let cleaned = match cors_proxy_url
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
        {
            Some(raw) => Some(self.validate_cors_proxy_url(&raw)?),
            None => None,
        };
        self.default_cors_proxy_url = cleaned;
        Ok(())
    }

    /// Resolve effective Web WASM CORS proxy (`per_fed.or(global_default)`).
    /// Strictly returns `None` on native platforms so Desktop/Android never route through Web CORS proxies.
    pub(crate) fn effective_cors_proxy<'a>(&'a self, per_fed: Option<&'a str>) -> Option<&'a str> {
        #[cfg(target_arch = "wasm32")]
        {
            per_fed
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(self.default_cors_proxy_url.as_deref())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = per_fed;
            None
        }
    }

    pub async fn set_federation_cors_proxy(
        &mut self,
        fed_id: &Hash32,
        cors_proxy_url: Option<String>,
    ) -> ScrupleResult<()> {
        let cleaned = match cors_proxy_url
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
        {
            Some(raw) => Some(self.validate_cors_proxy_url(&raw)?),
            None => None,
        };
        self.federation_rec_mut(fed_id)?.cors_proxy_url = cleaned;
        self.save().await
    }

    pub async fn set_soft_balance_cap(
        &mut self,
        fed_id: &Hash32,
        cap_grains: u64,
    ) -> ScrupleResult<()> {
        self.federation_rec_mut(fed_id)?.soft_balance_cap_grains = cap_grains;
        self.save().await
    }

    pub async fn remove_federation(&mut self, fed_id: &Hash32) -> ScrupleResult<()> {
        if self.balance_for_federation(fed_id) > 0 {
            return Err(ScrupleError::InvalidArgument(
                "Cannot remove a federation with a non-zero unspent balance".into(),
            ));
        }
        if self.state.notes.iter().any(|n| {
            n.fed_id == *fed_id
                && matches!(
                    n.state,
                    EcashNoteState::PendingSend { .. } | EcashNoteState::PendingMelt { .. }
                )
        }) {
            return Err(ScrupleError::InvalidArgument(
                "Cannot remove a federation with in-flight pending send or melt notes".into(),
            ));
        }
        if self.state.pending_sends.values().any(|s| s.fed_id == *fed_id) {
            return Err(ScrupleError::InvalidArgument(
                "Cannot remove a federation with an in-flight pending send".into(),
            ));
        }
        if self.state.pending_melts.values().any(|m| m.fed_id == *fed_id) {
            return Err(ScrupleError::InvalidArgument(
                "Cannot remove a federation with an in-flight L1 melt withdrawal".into(),
            ));
        }
        let fed_prefix = format!("{}:", hex::encode(fed_id));
        if self
            .state
            .pending_receives
            .keys()
            .any(|k| k.starts_with(&fed_prefix))
        {
            return Err(ScrupleError::InvalidArgument(
                "Cannot remove a federation with an in-flight pending receive".into(),
            ));
        }
        if self
            .state
            .outgoing_tokens
            .iter()
            .any(|t| t.fed_id == *fed_id && t.status == OutgoingTokenStatus::Unclaimed)
        {
            return Err(ScrupleError::InvalidArgument(
                "Cannot remove a federation while unclaimed outgoing bearer tokens exist — reclaim or wait for claim first".into(),
            ));
        }
        let now_secs = self.clock.now_secs();
        if self.state.pending_mint_quotes.values().any(|q| {
            q.fed_id == *fed_id
                && !matches!(
                    q.quote.state,
                    MintQuoteState::Expired | MintQuoteState::DoubleSpendDetected
                )
                && (q.quote.expiry_unix == 0 || now_secs <= q.quote.expiry_unix.saturating_add(3600))
        }) {
            return Err(ScrupleError::InvalidArgument(
                "Cannot remove a federation while an active deposit mint quote is pending".into(),
            ));
        }
        self.state.federations.remove(&hex::encode(fed_id));
        self.save().await
    }

    pub(crate) fn federation_rec(&self, fed_id: &Hash32) -> ScrupleResult<&FederationRecord> {
        let key = hex::encode(fed_id);
        self.state
            .federations
            .get(&key)
            .ok_or(ScrupleError::UnknownFederation(key))
    }

    pub(crate) fn federation_rec_mut(&mut self, fed_id: &Hash32) -> ScrupleResult<&mut FederationRecord> {
        let key = hex::encode(fed_id);
        self.state
            .federations
            .get_mut(&key)
            .ok_or(ScrupleError::UnknownFederation(key))
    }

    pub(crate) async fn prepare_input_witness_dtos(
        &mut self,
        fed_id: &Hash32,
        in_tree_id: u32,
        notes: &[EcashNote],
        known_root: Option<&MerkleRootResponse>,
    ) -> ScrupleResult<(Vec<StarkInputWitnessDto>, Vec<Hash32>, Vec<Hash32>, Hash32)> {
        let specs: Vec<InputWitnessSpec> = notes
            .iter()
            .map(|n| InputWitnessSpec {
                secret: n.secret,
                amount: n.amount,
                leaf_index: n.leaf_index,
                lock_hash: n.lock_hash,
            })
            .collect();
        self.prepare_input_witnesses_for_specs(fed_id, in_tree_id, &specs, known_root)
            .await
    }

    pub(crate) async fn prepare_input_witnesses_for_specs(
        &mut self,
        fed_id: &Hash32,
        in_tree_id: u32,
        specs: &[InputWitnessSpec],
        known_root: Option<&MerkleRootResponse>,
    ) -> ScrupleResult<(Vec<StarkInputWitnessDto>, Vec<Hash32>, Vec<Hash32>, Hash32)> {
        let fed_key = hex::encode(fed_id);
        let rec = self.federation_rec(fed_id)?.clone();

        let mut unique_buckets: Vec<u32> = Vec::new();
        for spec in specs {
            let b = spec.leaf_index / SUBTREE_BUCKET_SIZE;
            if !unique_buckets.contains(&b) {
                unique_buckets.push(b);
            }
        }

        let mut last_err = None;
        for attempt in 0..SUBTREE_SYNC_MAX_ATTEMPTS {
            let min_epoch_id = self
                .state
                .federations
                .get(&fed_key)
                .map(|f| f.last_attested_epoch_id);
            let min_epoch_ts = self
                .state
                .federations
                .get(&fed_key)
                .map(|f| f.last_attested_epoch_timestamp);

            let mut root_resp = match known_root {
                Some(kr) if attempt == 0 && kr.tree_id == in_tree_id => kr.clone(),
                _ => {
                    self.fetch_verified_root_failover(
                        &rec.info,
                        &rec.guardian_urls,
                        rec.cors_proxy_url.as_deref(),
                        in_tree_id,
                        min_epoch_id,
                        min_epoch_ts,
                    )
                    .await?
                }
            };
            let mut anchor_root = root_resp.anchor_root;

            let mut bucket_cache: BTreeMap<u32, MerkleSubtreeResponse> = BTreeMap::new();
            let mut from_cache_set: BTreeSet<u32> = BTreeSet::new();
            let mut to_fetch: Vec<u32> = Vec::new();

            for &bucket_index in &unique_buckets {
                let sub_key = FederationRecord::subtree_key(in_tree_id, bucket_index);
                let cached = self
                    .state
                    .federations
                    .get(&fed_key)
                    .and_then(|f| f.cached_subtrees.get(&sub_key))
                    .filter(|s| {
                        s.anchor_root == anchor_root && s.bucket_height == SUBTREE_BUCKET_HEIGHT
                    })
                    .cloned();
                match cached {
                    Some(s) => {
                        from_cache_set.insert(bucket_index);
                        bucket_cache.insert(bucket_index, s);
                    }
                    None => to_fetch.push(bucket_index),
                }
            }

            if !to_fetch.is_empty() {
                let engine_ref: &Self = &*self;
                let futs = to_fetch.iter().map(|&bucket_index| {
                    let urls = rec.guardian_urls.clone();
                    let proxy = rec.cors_proxy_url.clone();
                    let path = format!("/v1/merkle/subtree/{in_tree_id}/{bucket_index}");
                    async move {
                        let sub: MerkleSubtreeResponse = engine_ref
                            .get_json_failover(&urls, proxy.as_deref(), &path, true)
                            .await?;
                        Ok::<_, ScrupleError>((bucket_index, sub))
                    }
                });
                let results = futures::future::join_all(futs).await;
                for res in results {
                    let (b, sub) = res?;
                    bucket_cache.insert(b, sub);
                }
            }

            // If all buckets share a single newer anchor_root (epoch committed between
            // root fetch and subtree fetch), fetch a fresh full MerkleRootResponse cleanly
            // instead of mutating `anchor_root` without matching epoch_id/guardian_sigs.
            if let Some(first_sr) = bucket_cache.values().next().map(|s| s.anchor_root)
                && first_sr != anchor_root
                && bucket_cache.values().all(|s| s.anchor_root == first_sr)
            {
                let fresh_root = self
                    .fetch_verified_root_failover(
                        &rec.info,
                        &rec.guardian_urls,
                        rec.cors_proxy_url.as_deref(),
                        in_tree_id,
                        min_epoch_id,
                        min_epoch_ts,
                    )
                    .await?;
                root_resp = fresh_root;
                anchor_root = root_resp.anchor_root;
            }

            // Ensure every bucket converged on the same attested `anchor_root`.
            if !bucket_cache.values().all(|s| s.anchor_root == anchor_root) {
                for &b in &from_cache_set {
                    let sub_key = FederationRecord::subtree_key(in_tree_id, b);
                    if let Some(f) = self.state.federations.get_mut(&fed_key) {
                        f.cached_subtrees.remove(&sub_key);
                    }
                }
                last_err = Some(ScrupleError::InvalidSubtree(
                    "multi-bucket subtree fetch spanned an epoch rollover; retrying".into(),
                ));
                continue;
            }

            let mut dtos = Vec::with_capacity(specs.len());
            let mut nullifiers = Vec::with_capacity(specs.len());
            let mut lock_hashes = Vec::with_capacity(specs.len());
            let mut mismatch = false;

            for spec in specs {
                let bucket_index = spec.leaf_index / SUBTREE_BUCKET_SIZE;
                let Some(subtree) = bucket_cache.get(&bucket_index) else {
                    return Err(ScrupleError::InvalidSubtree(format!(
                        "missing fetched subtree bucket {bucket_index}"
                    )));
                };
                let note_id = compute_note_id(&spec.secret);
                let cm = compute_commitment(
                    fed_id,
                    in_tree_id,
                    spec.amount,
                    &spec.lock_hash,
                    &note_id,
                )?;
                let nf = compute_nullifier(fed_id, in_tree_id, &cm, &spec.secret);
                match verify_and_extract_subtree_path(
                    &rec.info,
                    subtree,
                    &root_resp,
                    spec.leaf_index,
                    &cm,
                    min_epoch_id,
                    min_epoch_ts,
                ) {
                    Ok(path) => {
                        nullifiers.push(nf);
                        lock_hashes.push(spec.lock_hash);
                        dtos.push(StarkInputWitnessDto {
                            secret_hex: hex::encode(spec.secret),
                            amount: spec.amount,
                            leaf_index: spec.leaf_index,
                            merkle_path_hex: path.siblings.iter().map(hex::encode).collect(),
                        });
                    }
                    Err(err @ ScrupleError::InvalidSubtree(_)) => {
                        if from_cache_set.contains(&bucket_index) {
                            let sub_key = FederationRecord::subtree_key(in_tree_id, bucket_index);
                            if let Some(f) = self.state.federations.get_mut(&fed_key) {
                                f.cached_subtrees.remove(&sub_key);
                            }
                        }
                        self.advance_guardian_cursor(rec.guardian_urls.len());
                        last_err = Some(err);
                        mismatch = true;
                        break;
                    }
                    Err(err) => return Err(err),
                }
            }
            if mismatch {
                continue;
            }

            self.record_attested_epoch(fed_id, root_resp.epoch_id, root_resp.epoch_timestamp);
            for (&bucket_index, subtree) in &bucket_cache {
                if !from_cache_set.contains(&bucket_index)
                    && subtree.anchor_root == root_resp.anchor_root
                    && subtree.bucket_height == SUBTREE_BUCKET_HEIGHT
                {
                    let sub_key = FederationRecord::subtree_key(in_tree_id, bucket_index);
                    self.cache_subtree_bounded(&fed_key, sub_key, subtree.clone());
                }
            }
            return Ok((dtos, nullifiers, lock_hashes, anchor_root));
        }

        Err(last_err.unwrap_or_else(|| {
            ScrupleError::InvalidSubtree(
                "failed to converge multi-input Merkle subtrees on a single attested anchor root"
                    .into(),
            )
        }))
    }
}

pub(crate) struct InputWitnessSpec {
    pub(crate) secret: Hash32,
    pub(crate) amount: u64,
    pub(crate) leaf_index: u32,
    pub(crate) lock_hash: Hash32,
}

pub(crate) fn normalize_guardian_url_for(
    raw: &str,
    allow_onion: bool,
    allow_loopback: bool,
) -> Option<String> {
    canonicalize_guardian_url(raw, allow_onion, allow_loopback)
}

/// Rank MintQuote progression for multi-guardian `poll_mint_quote` selection (`P1-1`).
pub(crate) fn mint_quote_progress_key(q: &MintQuote) -> (u8, u64, u64, usize) {
    let rank = match q.state {
        MintQuoteState::Issued => 6,
        MintQuoteState::Paid => 5,
        MintQuoteState::SeenMempool => 4,
        MintQuoteState::Unpaid => 3,
        MintQuoteState::Expired => 2,
        MintQuoteState::DoubleSpendDetected => 1,
    };
    (rank, q.confirmations, q.credited_grains, q.additional_quote_ids.len())
}

/// Deterministic receive swap `request_id` (`P1-5`) derived from seed + output counter + input nullifier
/// for cleaner crash & multi-device idempotency.
pub(crate) fn derive_receive_request_id(
    master_seed: &[u8; 64],
    fed_id: &Hash32,
    out_tree_id: u32,
    counter: u32,
    first_nullifier: &Hash32,
) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"scruple-ecash-rx-reqid-v1");
    h.update(master_seed);
    h.update(fed_id);
    h.update(&out_tree_id.to_le_bytes());
    h.update(&counter.to_le_bytes());
    h.update(first_nullifier);
    let digest = h.finalize();
    format!("swap_rx_{}", hex::encode(&digest.as_bytes()[..16]))
}

/// Resolve and validate canonical guardian URLs from `FederationInfo`, rejecting duplicate
/// canonical URLs across distinct guardians in federated mode (`M-7` alias inflation defense)
/// and enforcing `threshold <= urls.len() <= guardians_total`.
/// M12 dust-piggyback batch packer (`P1-5`): packs 1 largest + up to 3 smallest retired notes
/// per batch (`MAX_SWAP_INPUTS = 4`) so sub-`swap_fee` dust notes ride along above `swap_fee`.
pub(crate) fn pack_m12_migration_batches(mut notes: Vec<EcashNote>) -> Vec<Vec<EcashNote>> {
    notes.sort_by_key(|n| n.amount);
    let mut batches: Vec<Vec<EcashNote>> = Vec::new();
    while !notes.is_empty() {
        let mut batch = Vec::with_capacity(MAX_SWAP_INPUTS);
        if let Some(largest) = notes.pop() {
            batch.push(largest);
        }
        while batch.len() < MAX_SWAP_INPUTS && !notes.is_empty() {
            batch.push(notes.remove(0));
        }
        batches.push(batch);
    }
    batches
}

pub(crate) fn resolve_guardian_urls(
    info: &FederationInfo,
    bootstrap: &[String],
    allow_onion: bool,
    allow_loopback: bool,
) -> ScrupleResult<Vec<String>> {
    let max_guardians = info.custody.guardians_total as usize;
    let mut advertised: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    for g in &info.custody.guardians {
        if let Some(norm) = normalize_guardian_url_for(&g.url, allow_onion, allow_loopback) {
            if !seen.insert(norm.clone()) {
                if max_guardians > 1 {
                    return Err(ScrupleError::InvalidFederation(format!(
                        "duplicate canonical guardian URL '{norm}' across distinct guardians"
                    )));
                }
                continue;
            }
            advertised.push(norm);
        }
    }
    if max_guardians <= 1 {
        let first = bootstrap
            .first()
            .cloned()
            .or_else(|| advertised.into_iter().next())
            .ok_or_else(|| ScrupleError::InvalidFederation("no valid guardian URL".into()))?;
        return Ok(vec![first]);
    }
    let urls = if advertised.len() == max_guardians {
        advertised
    } else {
        let mut merged = Vec::new();
        let mut mseen = BTreeSet::new();
        for u in advertised.into_iter().chain(bootstrap.iter().cloned()) {
            if mseen.insert(u.clone()) {
                merged.push(u);
            }
        }
        if merged.len() > max_guardians {
            return Err(ScrupleError::InvalidFederation(format!(
                "distinct guardian URLs ({}) exceed guardians_total ({max_guardians}) — alias inflation rejected",
                merged.len()
            )));
        }
        merged
    };
    if urls.len() < info.custody.threshold as usize {
        return Err(ScrupleError::InvalidFederation(format!(
            "distinct valid guardian URLs ({}) < BFT threshold ({})",
            urls.len(),
            info.custody.threshold
        )));
    }
    Ok(urls)
}

pub(crate) fn random_request_id(prefix: &str) -> String {
    let mut bytes = [0u8; 8];
    OsRng.fill_bytes(&mut bytes);
    format!("{prefix}_{}", hex::encode(bytes))
}

pub(crate) fn is_failover_error(err: &ScrupleError) -> bool {
    match err {
        ScrupleError::Transport(_) => true,
        ScrupleError::Api {
            status: 429,
            detail,
            ..
        } => {
            // Global BFT per-address unpaid quote caps apply identically across every
            // guardian; failing over would only hammer sibling guardians.
            !detail.to_ascii_lowercase().contains("per-address cap reached")
        }
        ScrupleError::Api { status, .. } => *status >= 500,
        _ => false,
    }
}

pub(crate) fn decode_gateway_response<T: DeserializeOwned>(resp: HttpResponse) -> ScrupleResult<T> {
    if (200..300).contains(&resp.status) {
        serde_json::from_slice(&resp.body)
            .map_err(|e| ScrupleError::InvalidResponse(format!("decode gateway JSON: {e}")))
    } else if let Ok(err_body) = serde_json::from_slice::<GatewayErrorBody>(&resp.body) {
        Err(ScrupleError::Api {
            status: resp.status,
            code: err_body.code,
            detail: err_body.detail,
        })
    } else {
        Err(ScrupleError::Api {
            status: resp.status,
            code: u32::from(resp.status),
            detail: String::from_utf8_lossy(&resp.body).into_owned(),
        })
    }
}

/// Canonical receive idempotency key over the FULL sorted set of input nullifiers
/// (`blake3("scruple-rx-key-v1" || sorted_nullifiers)`), preventing collisions on multi-note
/// tokens that share their first note.
pub(crate) fn compute_pending_rx_key(fed_key: &str, in_tree_id: u32, pre_nullifiers: &[Hash32]) -> String {
    let mut sorted = pre_nullifiers.to_vec();
    sorted.sort_unstable();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"scruple-rx-key-v1");
    for nf in &sorted {
        hasher.update(nf);
    }
    format!("{fed_key}:{in_tree_id}:{}", hex::encode(hasher.finalize().as_bytes()))
}

/// Build ONE shared `(Option<real_idx>, nullifier)` padded pool per checkstate fanout chunk.
///
/// When `deterministic_salt` is `Some((master_seed, fed_id, tree_id, epoch_bucket, chunk_idx))`,
/// decoys are derived deterministically so longitudinal syncs across epochs cannot isolate real
/// nullifiers via cross-sync intersection.
pub(crate) fn build_shared_checkstate_pool(
    real_nullifiers: &[Hash32],
    deterministic_salt: Option<(&[u8; 64], &Hash32, u32, u64, u32)>,
) -> Vec<(Option<usize>, Hash32)> {
    let target_len = real_nullifiers
        .len()
        .max(CHECKSTATE_PADDING_MULTIPLE)
        .div_ceil(CHECKSTATE_PADDING_MULTIPLE)
        * CHECKSTATE_PADDING_MULTIPLE;
    let mut pool: Vec<(Option<usize>, Hash32)> = Vec::with_capacity(target_len);
    for (i, &nf) in real_nullifiers.iter().enumerate() {
        pool.push((Some(i), nf));
    }
    let mut decoy_idx = 0u32;
    while pool.len() < target_len {
        let decoy = if let Some((seed, fed_id, tree_id, epoch_bucket, chunk_idx)) =
            deterministic_salt
        {
            let mut h = blake3::Hasher::new();
            h.update(b"scruple-decoy-v1");
            h.update(seed);
            h.update(fed_id);
            h.update(&tree_id.to_le_bytes());
            h.update(&epoch_bucket.to_le_bytes());
            h.update(&chunk_idx.to_le_bytes());
            h.update(&decoy_idx.to_le_bytes());
            *h.finalize().as_bytes()
        } else {
            let mut bytes = [0u8; 32];
            OsRng.fill_bytes(&mut bytes);
            bytes
        };
        decoy_idx = decoy_idx.saturating_add(1);
        pool.push((None, decoy));
    }
    pool
}

/// Independently shuffle a shared padded pool for one guardian request, returning
/// `(shuffled_nullifiers, real_positions)`.
pub(crate) fn shuffle_checkstate_pool(
    shared_pool: &[(Option<usize>, Hash32)],
    real_count: usize,
) -> (Vec<Hash32>, Vec<usize>) {
    let mut tagged = shared_pool.to_vec();
    tagged.shuffle(&mut OsRng);
    let mut real_positions = vec![0usize; real_count];
    let mut padded = Vec::with_capacity(tagged.len());
    for (pos, (idx_opt, nf)) in tagged.into_iter().enumerate() {
        if let Some(i) = idx_opt {
            real_positions[i] = pos;
        }
        padded.push(nf);
    }
    (padded, real_positions)
}

pub(crate) fn build_padded_restore_batch(real_tags: &[HintTag]) -> Vec<HintTag> {
    let target_len = real_tags
        .len()
        .max(RESTORE_PADDING_MULTIPLE)
        .div_ceil(RESTORE_PADDING_MULTIPLE)
        * RESTORE_PADDING_MULTIPLE;
    let mut tags = real_tags.to_vec();
    while tags.len() < target_len {
        let mut decoy = [0u8; 16];
        OsRng.fill_bytes(&mut decoy);
        tags.push(decoy);
    }
    tags.shuffle(&mut OsRng);
    tags
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ecash::attest::verify_federation_info;
    use crate::ecash::state::{
        EcashTxKind, IssuedMintQuoteRef, OutgoingTokenRecord, PendingMeltRecord,
        PendingMintQuoteRecord,
    };
    use crate::traits::{
        HttpResponse, ScrupleClock, ScrupleStorage, ScrupleTransport, StarkProveRequest,
        TransportError,
    };
    use async_trait::async_trait;
    use fips204::ml_dsa_65;
    use fips204::traits::SerDes;
    use scruple_cash_core::{
        compute_federation_id, derive_mint_claim_keypair, CheckStateRequest, CheckStateResponse,
        CompactNote, CustodyConfig, CustodyMode, FeePolicy, GuardianDescriptor, L1Policy,
        LockDescriptor, MeltSpeed, MeltState, MintLimits, MintRequest, MintResponse,
        NullifierState, P2pkLock, TokenV1, TreesInfo, BEARER_LOCK_HASH, SUITE_PQ_STARK_BLAKE3,
        TOKEN_VERSION_V1,
    };
    use std::sync::atomic::Ordering;
    use std::sync::Mutex;

    const GOLDEN_24W: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";

    #[derive(Default)]
    pub(crate) struct MemStorage(pub(crate) Mutex<BTreeMap<String, Vec<u8>>>);

    #[async_trait(?Send)]
    impl ScrupleStorage for MemStorage {
        async fn load_blob(&self, key: &str) -> ScrupleResult<Option<Vec<u8>>> {
            Ok(self.0.lock().unwrap().get(key).cloned())
        }
        async fn save_blob(&self, key: &str, data: &[u8]) -> ScrupleResult<()> {
            self.0.lock().unwrap().insert(key.to_string(), data.to_vec());
            Ok(())
        }
        async fn delete_blob(&self, key: &str) -> ScrupleResult<()> {
            self.0.lock().unwrap().remove(key);
            Ok(())
        }
    }

    pub(crate) struct FixedClock(pub(crate) u64);
    impl ScrupleClock for FixedClock {
        fn now_secs(&self) -> u64 {
            self.0
        }
    }

    pub(crate) struct DummyProver;
    #[async_trait(?Send)]
    impl StarkProverBackend for DummyProver {
        async fn prove_swap_melt(&self, _req: &StarkProveRequest) -> ScrupleResult<String> {
            Ok("ZHVtbXk=".to_string())
        }
    }

    struct BftMockTransport {
        honest_info: FederationInfo,
        lying_info: FederationInfo,
        lying_url_prefix: String,
    }

    #[async_trait(?Send)]
    impl ScrupleTransport for BftMockTransport {
        async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
            if url.ends_with("/v1/info") {
                let info = if url.starts_with(&self.lying_url_prefix) {
                    &self.lying_info
                } else {
                    &self.honest_info
                };
                return Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(info).unwrap(),
                });
            }
            Ok(HttpResponse {
                status: 404,
                body: Vec::new(),
            })
        }

        async fn post_json(&self, url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
            if url.ends_with("/v1/checkstate") {
                let req: CheckStateRequest = serde_json::from_str(body_json).unwrap();
                let state = if url.starts_with(&self.lying_url_prefix) {
                    NullifierState::Unspent
                } else {
                    NullifierState::Spent
                };
                let resp = CheckStateResponse {
                    tree_id: req.tree_id,
                    states: vec![state; req.nullifiers.len()],
                    preimages: Vec::new(),
                };
                return Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&resp).unwrap(),
                });
            }
            Ok(HttpResponse {
                status: 404,
                body: Vec::new(),
            })
        }
    }

    fn make_test_3of4_fed_info(swap_fee: u64) -> FederationInfo {
        let mut guardians = Vec::new();
        for i in 0..4u8 {
            let (pk, _sk) = ml_dsa_65::try_keygen_with_rng(&mut OsRng).unwrap();
            let (cold_pk, _) = scruple_cash_core::generate_keypair_from_seed([i.wrapping_add(1); 32]);
            let (hot_pk, _) = scruple_cash_core::generate_keypair_from_seed([i.wrapping_add(11); 32]);
            guardians.push(GuardianDescriptor {
                guardian_id: i,
                name: format!("Guardian {i}"),
                url: format!("https://g{i}.mint.example"),
                mldsa65_pk: pk.into_bytes().to_vec(),
                cold_master_pk: cold_pk,
                hot_master_pk: hot_pk,
            });
        }
        let fed_id = compute_federation_id(3, 4, SUITE_PQ_STARK_BLAKE3, &guardians).unwrap();
        FederationInfo {
            federation_id: fed_id,
            network: Network::Mainnet,
            suite_id: SUITE_PQ_STARK_BLAKE3,
            status: FederationStatus::Active,
            migration_target_fed_id: None,
            migration_deadline_unix: None,
            epoch_id: 10,
            epoch_timestamp: 1_750_000_000,
            bft_epoch_seq: Some(1),
            custody: CustodyConfig {
                mode: CustodyMode::FederatedXsl2Tiered,
                threshold: 3,
                guardians_total: 4,
                guardians,
                cold_vault_addrs: vec![],
                hot_pool_addrs: vec![],
                hot_pool_cap_grains: 1_000_000_000,
                hot_hourly_rate_limit_grains: 100_000_000,
                hot_daily_rate_limit_grains: 500_000_000,
                hot_refill_threshold_grains: 50_000_000,
            },
            trees: TreesInfo {
                active_tree_id: 1,
                retired_trees: Vec::new(),
            },
            fees: FeePolicy {
                swap_fee_grains: swap_fee,
                min_melt_fee_reserve_grains: 2_000,
            },
            limits: MintLimits {
                min_mint_grains: 5_000,
                max_mint_grains: 10_000_000_000,
                min_melt_grains: 5_000,
                max_melt_grains: 10_000_000_000,
                max_stark_proof_bytes: 256_000,
                max_total_deposits_grains: None,
            },
            l1_policy: L1Policy {
                standard_confirmations: 3,
                fast_confirmations: Some(1),
                fast_mint_max_grains: 100_000_000,
                melt_batch_interval_secs: 60,
                melt_timeout_secs: 3600,
                late_deposit_monitor_secs: 30 * 86_400,
            },
            supported_lock_tags: Vec::new(),
            htlc_preimage_disclosure: false,
        }
    }

    fn dummy_note(fed_id: Hash32, tree_id: u32, leaf_index: u32, amount: u64) -> EcashNote {
        EcashNote {
            id: format!("n_{tree_id}_{leaf_index}"),
            fed_id,
            tree_id,
            leaf_index,
            amount,
            lock_hash: BEARER_LOCK_HASH,
            lock_desc: None,
            secret: [leaf_index as u8; 32],
            hd_counter: Some(leaf_index),
            state: EcashNoteState::Unspent,
            cached_path: None,
            cached_anchor_root: None,
        }
    }

    #[tokio::test]
    async fn bft_3of4_quorum_overrules_byzantine_guardian_on_info_and_checkstate() {
        let honest = make_test_3of4_fed_info(100);
        let mut lying = honest.clone();
        lying.fees.swap_fee_grains = 99_999; // Byzantine fee spoofing on guardian 0

        let transport = Arc::new(BftMockTransport {
            honest_info: honest.clone(),
            lying_info: lying,
            lying_url_prefix: "https://g0.mint.example".to_string(),
        });
        let engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_bft".to_string(),
            transport,
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();

        let urls: Vec<String> = honest.custody.guardians.iter().map(|g| g.url.clone()).collect();
        let agreed = engine
            .fetch_quorum_federation_info(&urls, None, Some(&honest.federation_id))
            .await
            .unwrap();
        assert_eq!(agreed.fees.swap_fee_grains, 100);

        // Insert federation into state and confirm BFT checkstate overrules lying guardian 0.
        let mut engine = engine;
        engine.state.federations.insert(
            hex::encode(honest.federation_id),
            FederationRecord {
                info: honest.clone(),
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );
        let states = engine
            .checkstate_padded(&honest.federation_id, 1, &[[0x42u8; 32]])
            .await
            .unwrap();
        assert_eq!(states, vec![NullifierState::Spent]);
    }

    #[tokio::test]
    async fn stark_cliff_selection_max_quotes_key_rotation_and_activity_dedup() {
        let info = make_test_3of4_fed_info(100);
        let fed_id = info.federation_id;
        let transport = Arc::new(BftMockTransport {
            honest_info: info.clone(),
            lying_info: info.clone(),
            lying_url_prefix: "https://none.invalid".to_string(),
        });
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_select".to_string(),
            transport,
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();

        // Pin deterministic SQIsign tip key & rotation behavior.
        let pk0_hex = engine.user_lock_pubkey_hex();
        let pk0_bytes: [u8; PK_LEN] = hex::decode(&pk0_hex).unwrap().try_into().unwrap();
        let (pk1_hex, prevs) = engine.rotate_tip_lock_key().await.unwrap();
        assert_ne!(pk0_hex, pk1_hex);
        assert_eq!(prevs, vec![pk0_hex.clone()]);
        assert_eq!(engine.all_user_lock_pubkeys_hex(), vec![pk0_hex, pk1_hex.clone()]);
        // Historical index-0 secret key remains spendable after rotation!
        assert!(engine.find_user_lock_sk(&pk0_bytes).is_some());

        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: vec!["https://g0.mint.example".to_string()],
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );

        // Active tree (1) notes: [10_000, 40_000, 60_000, 70_000, 15_000]
        // Requesting 100_000 should pick the tightest 2-note pair (40_000 + 60_000 = 100_000 exact)
        // instead of 70_000 + 40_000 or 3+ notes!
        engine.state.notes = vec![
            dummy_note(fed_id, 1, 1, 10_000),
            dummy_note(fed_id, 1, 2, 40_000),
            dummy_note(fed_id, 1, 3, 60_000),
            dummy_note(fed_id, 1, 4, 70_000),
            dummy_note(fed_id, 1, 5, 15_000),
        ];
        let picked = engine.select_unspent_notes(&fed_id, 100_000).unwrap();
        assert_eq!(picked.len(), 2);
        let sum: u64 = picked.iter().map(|n| n.amount).sum();
        assert_eq!(sum, 100_000);

        // 5 notes on one tree -> requires 1 consolidation step (4->1 leaves 2 notes <= 4).
        let sq = engine.max_sendable_quote(&fed_id);
        assert!(sq.requires_consolidation);
        assert_eq!(sq.consolidation_steps, 1);
        assert_eq!(sq.estimated_fee_grains, 200);
        assert_eq!(sq.max_grains, 195_000 - 200);

        // Retired tree (0) note takes priority over active tree (1) notes when sufficient.
        engine.state.notes.push(dummy_note(fed_id, 0, 9, 50_000));
        let retired_pick = engine.select_unspent_notes(&fed_id, 45_000).unwrap();
        assert_eq!(retired_pick.len(), 1);
        assert_eq!(retired_pick[0].tree_id, 0);

        // Deterministic activity dedup never creates duplicate rows on repeated restore.
        let rec = EcashTxRecord {
            id: "restore:abc:1:1".to_string(),
            kind: EcashTxKind::Restored,
            fed_id_hex: hex::encode(fed_id),
            amount_grains: 10_000,
            fee_grains: 0,
            timestamp: 1_750_000_000,
            memo: "Restored".to_string(),
            reference: None,
            counterparty_pubkey: None,
        };
        engine.record_activity_dedup(rec.clone()).await.unwrap();
        engine.record_activity_dedup(rec).await.unwrap();
        assert_eq!(engine.state.tx_history.len(), 1);
    }

    pub(crate) fn make_test_3of4_with_keys(
        swap_fee: u64,
    ) -> (FederationInfo, Vec<ml_dsa_65::PrivateKey>) {
        let mut guardians = Vec::new();
        let mut sks = Vec::new();
        for i in 0..4u8 {
            let (pk, sk) = ml_dsa_65::try_keygen_with_rng(&mut OsRng).unwrap();
            let (cold_pk, _) = scruple_cash_core::generate_keypair_from_seed([i.wrapping_add(1); 32]);
            let (hot_pk, _) = scruple_cash_core::generate_keypair_from_seed([i.wrapping_add(11); 32]);
            guardians.push(GuardianDescriptor {
                guardian_id: i,
                name: format!("Guardian {i}"),
                url: format!("https://g{i}.mint.example"),
                mldsa65_pk: pk.into_bytes().to_vec(),
                cold_master_pk: cold_pk,
                hot_master_pk: hot_pk,
            });
            sks.push(sk);
        }
        let fed_id = compute_federation_id(3, 4, SUITE_PQ_STARK_BLAKE3, &guardians).unwrap();
        let info = FederationInfo {
            federation_id: fed_id,
            network: Network::Mainnet,
            suite_id: SUITE_PQ_STARK_BLAKE3,
            status: FederationStatus::Active,
            migration_target_fed_id: None,
            migration_deadline_unix: None,
            epoch_id: 10,
            epoch_timestamp: 1_750_000_000,
            bft_epoch_seq: Some(1),
            custody: CustodyConfig {
                mode: CustodyMode::FederatedXsl2Tiered,
                threshold: 3,
                guardians_total: 4,
                guardians,
                cold_vault_addrs: vec![],
                hot_pool_addrs: vec![],
                hot_pool_cap_grains: 1_000_000_000,
                hot_hourly_rate_limit_grains: 100_000_000,
                hot_daily_rate_limit_grains: 500_000_000,
                hot_refill_threshold_grains: 50_000_000,
            },
            trees: TreesInfo {
                active_tree_id: 1,
                retired_trees: Vec::new(),
            },
            fees: FeePolicy {
                swap_fee_grains: swap_fee,
                min_melt_fee_reserve_grains: 2_000,
            },
            limits: MintLimits {
                min_mint_grains: 5_000,
                max_mint_grains: 10_000_000_000,
                min_melt_grains: 5_000,
                max_melt_grains: 10_000_000_000,
                max_stark_proof_bytes: 256_000,
                max_total_deposits_grains: None,
            },
            l1_policy: L1Policy {
                standard_confirmations: 3,
                fast_confirmations: Some(1),
                fast_mint_max_grains: 100_000_000,
                melt_batch_interval_secs: 60,
                melt_timeout_secs: 3600,
                late_deposit_monitor_secs: 30 * 86_400,
            },
            supported_lock_tags: Vec::new(),
            htlc_preimage_disclosure: false,
        };
        (info, sks)
    }

    pub(crate) fn sign_digest_quorum(
        digest: &Hash32,
        sks: &[ml_dsa_65::PrivateKey],
        count: usize,
    ) -> Vec<scruple_cash_core::GuardianSignature> {
        use fips204::traits::Signer;
        sks.iter()
            .enumerate()
            .take(count)
            .map(|(i, sk)| {
                let sig = sk
                    .try_sign_with_rng(&mut OsRng, digest, scruple_cash_core::MLDSA65_BFT_CONTEXT)
                    .unwrap();
                scruple_cash_core::GuardianSignature {
                    guardian_id: i as u8,
                    signature: sig.to_vec(),
                }
            })
            .collect()
    }

    pub(crate) fn build_valid_bucket0_subtree_and_root(
        info: &FederationInfo,
        sks: &[ml_dsa_65::PrivateKey],
        tree_id: u32,
        epoch_id: u64,
        epoch_timestamp: u64,
        leaf_cms: &[(u32, Hash32)],
    ) -> (MerkleRootResponse, MerkleSubtreeResponse) {
        let mut leaves = vec![[0u8; 32]; SUBTREE_BUCKET_SIZE as usize];
        let mut max_leaf = 0u32;
        for &(idx, cm) in leaf_cms {
            leaves[idx as usize] = scruple_cash_core::merkle_leaf_hash(&cm);
            max_leaf = max_leaf.max(idx);
        }
        let mut level = leaves.clone();
        for _ in 0..SUBTREE_BUCKET_HEIGHT {
            let half = level.len() / 2;
            let mut next = Vec::with_capacity(half);
            for i in 0..half {
                next.push(scruple_cash_core::merkle_node_hash(
                    &level[2 * i],
                    &level[2 * i + 1],
                ));
            }
            level = next;
        }
        let mut cur = level[0];
        let upper_len = scruple_cash_core::TREE_DEPTH - SUBTREE_BUCKET_HEIGHT as usize;
        let upper_siblings = vec![[0u8; 32]; upper_len];
        for sib in &upper_siblings {
            cur = scruple_cash_core::merkle_node_hash(&cur, sib);
        }
        let anchor_root = cur;
        let leaf_count = max_leaf + 1;
        let digest = scruple_cash_core::epoch_attestation_digest(
            &info.federation_id,
            epoch_id,
            epoch_timestamp,
            tree_id,
            leaf_count,
            &anchor_root,
        );
        let sigs = sign_digest_quorum(&digest, sks, info.custody.threshold as usize);
        let root = MerkleRootResponse {
            tree_id,
            state: scruple_cash_core::TreeState::Active,
            leaf_count,
            anchor_root,
            epoch_id,
            epoch_timestamp,
            guardian_sigs: sigs.clone(),
        };
        let subtree = MerkleSubtreeResponse {
            tree_id,
            bucket_index: 0,
            bucket_height: SUBTREE_BUCKET_HEIGHT,
            leaves,
            upper_siblings,
            anchor_root,
            epoch_id,
            epoch_timestamp,
            guardian_sigs: sigs,
        };
        (root, subtree)
    }

    #[tokio::test]
    async fn bft_3of4_checkstate_2_spent_2_timeout_fails_closed() {
        let info = make_test_3of4_fed_info(100);
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();

        struct TwoSpentTwoTimeout;
        #[async_trait(?Send)]
        impl ScrupleTransport for TwoSpentTwoTimeout {
            async fn get(&self, _url: &str) -> Result<HttpResponse, TransportError> {
                Err(TransportError::Timeout("timeout".into()))
            }
            async fn post_json(&self, url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
                if url.starts_with("https://g0.") || url.starts_with("https://g1.") {
                    let req: CheckStateRequest = serde_json::from_str(body_json).unwrap();
                    let resp = CheckStateResponse {
                        tree_id: req.tree_id,
                        states: vec![NullifierState::Spent; req.nullifiers.len()],
                        preimages: Vec::new(),
                    };
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&resp).unwrap(),
                    });
                }
                Err(TransportError::Timeout("guardian timed out".into()))
            }
        }

        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_3of4_fail_closed".into(),
            Arc::new(TwoSpentTwoTimeout),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(info.federation_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );

        // 2 Spent + 2 Timeouts in a 3-of-4 federation MUST fail closed (never fall through to Unspent!).
        let err = engine
            .checkstate_padded(&info.federation_id, 1, &[[0x77u8; 32]])
            .await
            .unwrap_err();
        assert!(matches!(err, ScrupleError::InvalidAttestation(_) | ScrupleError::Transport(_)));
    }

    #[tokio::test]
    async fn checkstate_fanout_shares_decoy_set_independently_shuffled_per_guardian() {
        let info = make_test_3of4_fed_info(100);
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();
        let seen_batches: Arc<Mutex<Vec<Vec<Hash32>>>> = Arc::new(Mutex::new(Vec::new()));

        struct CaptureTransport(Arc<Mutex<Vec<Vec<Hash32>>>>);
        #[async_trait(?Send)]
        impl ScrupleTransport for CaptureTransport {
            async fn get(&self, _url: &str) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse { status: 404, body: Vec::new() })
            }
            async fn post_json(&self, _url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
                let req: CheckStateRequest = serde_json::from_str(body_json).unwrap();
                self.0.lock().unwrap().push(req.nullifiers.clone());
                let resp = CheckStateResponse {
                    tree_id: req.tree_id,
                    states: vec![NullifierState::Unspent; req.nullifiers.len()],
                    preimages: Vec::new(),
                };
                Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&resp).unwrap(),
                })
            }
        }

        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_shared_decoys".into(),
            Arc::new(CaptureTransport(seen_batches.clone())),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(info.federation_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );

        let real_nf = [0x99u8; 32];
        let states = engine
            .checkstate_padded(&info.federation_id, 1, &[real_nf])
            .await
            .unwrap();
        assert_eq!(states, vec![NullifierState::Unspent]);

        let batches = seen_batches.lock().unwrap();
        assert_eq!(batches.len(), 4);
        // Every guardian MUST receive the EXACT SAME multiset (no 2-guardian intersection leak!).
        let set0: BTreeSet<Hash32> = batches[0].iter().copied().collect();
        assert_eq!(set0.len(), CHECKSTATE_PADDING_MULTIPLE);
        for b in batches.iter().skip(1) {
            let s: BTreeSet<Hash32> = b.iter().copied().collect();
            assert_eq!(s, set0, "colluding guardians must see identical decoy multiset");
        }
        // Independent shuffling means not all 4 permutations are identical (prob ~1/(32!)^3).
        assert!(batches.iter().any(|b| b != &batches[0]));
    }

    #[tokio::test]
    async fn byzantine_guardian0_corrupt_subtree_and_bucket_height_zero_failover_cleanly() {
        let (info, sks) = make_test_3of4_with_keys(100);
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();
        let cm = [0x55u8; 32];
        let (root, honest_sub) =
            build_valid_bucket0_subtree_and_root(&info, &sks, 1, 12, 1_750_000_100, &[(3, cm)]);

        struct ByzantineG0Subtree {
            root: MerkleRootResponse,
            honest_sub: MerkleSubtreeResponse,
            mode_zero_height: bool,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for ByzantineG0Subtree {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.contains("/v1/merkle/root/") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.root).unwrap(),
                    });
                }
                if url.contains("/v1/merkle/subtree/") {
                    let sub = if url.starts_with("https://g0.") {
                        let mut bad = self.honest_sub.clone();
                        if self.mode_zero_height {
                            bad.bucket_height = 0;
                            bad.leaves = vec![bad.leaves[3]];
                        } else {
                            // Corrupt leaf 3 so commitment fails verification.
                            bad.leaves[3] = [0xFFu8; 32];
                        }
                        bad
                    } else {
                        self.honest_sub.clone()
                    };
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&sub).unwrap(),
                    });
                }
                Ok(HttpResponse { status: 404, body: Vec::new() })
            }
            async fn post_json(&self, _url: &str, _body: &str) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse { status: 404, body: Vec::new() })
            }
        }

        for mode_zero_height in [false, true] {
            let mut engine = ScrupleEcashEngine::open_from_mnemonic(
                GOLDEN_24W,
                Network::Mainnet,
                "test_g0_failover".into(),
                Arc::new(ByzantineG0Subtree {
                    root: root.clone(),
                    honest_sub: honest_sub.clone(),
                    mode_zero_height,
                }),
                Arc::new(MemStorage::default()),
                Arc::new(DummyProver),
                Arc::new(FixedClock(1_750_000_100)),
            )
            .await
            .unwrap();
            engine.state.federations.insert(
                hex::encode(info.federation_id),
                FederationRecord {
                    info: info.clone(),
                    guardian_urls: urls.clone(),
                    cors_proxy_url: None,
                    soft_balance_cap_grains: 10_000_000_000,
                    cached_subtrees: BTreeMap::new(),
                    last_attested_epoch_id: 0,
                    last_attested_epoch_timestamp: 0,
                },
            );

            let (path, anchor) = engine
                .fetch_verified_subtree_path(&info.federation_id, 1, 3, &cm, Some(&root))
                .await
                .expect("must fail over past Byzantine G0 to honest guardian");
            assert_eq!(anchor, root.anchor_root);
            assert!(path.verify(&cm, 3, &anchor));
            // Cached subtree MUST be the canonical 1024-leaf subtree (never poisoned!).
            let cached = engine
                .state
                .federations
                .get(&hex::encode(info.federation_id))
                .unwrap()
                .cached_subtrees
                .get("1:0")
                .unwrap();
            assert_eq!(cached.bucket_height, SUBTREE_BUCKET_HEIGHT);
            assert_eq!(cached.leaves[3], scruple_cash_core::merkle_leaf_hash(&cm));
        }
    }

    #[tokio::test]
    async fn verify_federation_info_rejects_active_in_retired_and_duplicate_guardian_urls() {
        let mut info = make_test_3of4_fed_info(100);
        // 1. active_tree_id inside retired_trees -> rejected.
        info.trees.retired_trees.push(scruple_cash_core::RetiredTreeInfo {
            tree_id: info.trees.active_tree_id,
            final_root: [0x11; 32],
            leaf_count: 10,
            retired_at_epoch: 5,
            sunset_unix: 1_800_000_000,
        });
        assert!(verify_federation_info(&info).is_err());

        // 2. Duplicate retired_trees entry -> rejected.
        info.trees.retired_trees = vec![
            scruple_cash_core::RetiredTreeInfo {
                tree_id: 0,
                final_root: [0x11; 32],
                leaf_count: 10,
                retired_at_epoch: 5,
                sunset_unix: 1_800_000_000,
            },
            scruple_cash_core::RetiredTreeInfo {
                tree_id: 0,
                final_root: [0x11; 32],
                leaf_count: 10,
                retired_at_epoch: 5,
                sunset_unix: 1_800_000_000,
            },
        ];
        assert!(verify_federation_info(&info).is_err());

        // 3. Duplicate canonical guardian URLs across distinct guardians -> rejected by resolve_guardian_urls.
        let mut dup_url_info = make_test_3of4_fed_info(100);
        dup_url_info.custody.guardians[1].url = "HTTPS://G0.MINT.EXAMPLE:443/".to_string();
        assert!(resolve_guardian_urls(&dup_url_info, &[], false, false).is_err());
    }

    #[tokio::test]
    async fn remove_federation_blocks_when_inflight_quotes_or_melts_exist() {
        let info = make_test_3of4_fed_info(100);
        let fed_id = info.federation_id;
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_rm_fed".into(),
            Arc::new(BftMockTransport {
                honest_info: info.clone(),
                lying_info: info.clone(),
                lying_url_prefix: "https://none.invalid".into(),
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: vec!["https://g0.mint.example".into()],
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );

        // Active pending mint quote blocks removal even with 0 unspent balance.
        engine.state.pending_mint_quotes.insert(
            "q1".into(),
            PendingMintQuoteRecord {
                fed_id,
                quote: MintQuote {
                    quote_id: "q1".into(),
                    address: "xsl1p...".into(),
                    amount_grains: 50_000,
                    credited_grains: 50_000,
                    state: MintQuoteState::Paid,
                    expiry_unix: 1_750_003_600,
                    monitor_until_unix: 1_752_000_000,
                    confirmations: 3,
                    required_confirmations: 3,
                    l1_txid: None,
                    additional_quote_ids: vec![],
                    claim_pubkey: None,
                    guardian_sigs: vec![],
                },
                allocated_counter: None,
                claim_key_index: Some(0),
                created_at: 1_750_000_000,
            },
        );
        assert!(engine.remove_federation(&fed_id).await.is_err());
        engine.state.pending_mint_quotes.clear();

        // Unclaimed outgoing bearer token blocks removal.
        engine.state.outgoing_tokens.push(OutgoingTokenRecord {
            id: "out_1".into(),
            fed_id,
            amount_grains: 10_000,
            fee_grains: 1,
            memo: String::new(),
            token: "scashA...".into(),
            tree_id: 1,
            leaf_indices: vec![0],
            nullifiers_hex: vec!["aa".repeat(32)],
            created_at: 1_750_000_000,
            status: OutgoingTokenStatus::Unclaimed,
            send_counter: None,
            has_lock_descriptor: false,
        });
        assert!(engine.remove_federation(&fed_id).await.is_err());
        engine.state.outgoing_tokens.clear();

        // Pending melt blocks removal.
        engine.state.pending_melts.insert(
            "m1".into(),
            PendingMeltRecord {
                quote_id: "m1".into(),
                request_id: "melt_1".into(),
                fed_id,
                in_tree_id: 1,
                out_tree_id: 1,
                target_address: "xsl1p...".into(),
                amount_grains: 50_000,
                fee_reserve_grains: 2_000,
                input_note_ids: vec![],
                input_nullifiers: vec![],
                pending_change_notes: vec![],
                pending_refund_note: None,
                refund_note_id: None,
                refund_lock_hash: None,
                refund_recovery_hint: None,
                out_commitments: vec![],
                bind_digest: [0u8; 32],
                recovery_hints: vec![],
                submitted: true,
                state: MeltState::Pending,
                speed: MeltSpeed::Batched,
                l1_txid: None,
                created_at: 1_750_000_000,
            },
        );
        assert!(engine.remove_federation(&fed_id).await.is_err());
        engine.state.pending_melts.clear();

        // Clean empty federation can be removed.
        engine.remove_federation(&fed_id).await.unwrap();
        assert!(!engine.state.federations.contains_key(&hex::encode(fed_id)));
    }

    #[tokio::test]
    async fn receive_rejects_duplicate_notes_and_keys_multi_note_by_all_nfs() {
        let info = make_test_3of4_fed_info(100);
        let fed_id = info.federation_id;
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_dup_rx".into(),
            Arc::new(BftMockTransport {
                honest_info: info.clone(),
                lying_info: info.clone(),
                lying_url_prefix: "https://none.invalid".into(),
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: vec!["https://g0.mint.example".into()],
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );

        let n1 = CompactNote {
            tree_id: 1,
            leaf_index: 0,
            amount: 10_000,
            secret: [0x11u8; 32],
            lock_desc: None,
        };
        let dup_tok = TokenV1 {
            version: TOKEN_VERSION_V1,
            suite_id: SUITE_PQ_STARK_BLAKE3,
            fed_id,
            gateway_url: "https://g0.mint.example".into(),
            memo: String::new(),
            notes: vec![n1.clone(), n1],
        }
        .encode_string()
        .unwrap();
        let err = engine.receive_token(&dup_tok).await.unwrap_err();
        assert!(
            err.to_string().contains("duplicate note nullifier"),
            "expected duplicate note rejection, got: {err}"
        );

        // Multi-note keys must differ when note 1 differs even if note 0 is identical.
        let nf0 = [0x01u8; 32];
        let nf1 = [0x02u8; 32];
        let nf2 = [0x03u8; 32];
        let k_a = compute_pending_rx_key("fed", 1, &[nf0, nf1]);
        let k_b = compute_pending_rx_key("fed", 1, &[nf0, nf2]);
        let k_a_rev = compute_pending_rx_key("fed", 1, &[nf1, nf0]);
        assert_ne!(k_a, k_b);
        assert_eq!(k_a, k_a_rev);
    }

    #[tokio::test]
    async fn p2pk_refund_uses_attested_epoch_timestamp() {
        let (info, sks) = make_test_3of4_with_keys(10);
        let fed_id = info.federation_id;
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();
        // Attested epoch_timestamp is 1_750_000_000, while local wall clock is far ahead (2_000_000_000)!
        let (root, _) =
            build_valid_bucket0_subtree_and_root(&info, &sks, 1, 10, 1_750_000_000, &[]);

        struct AttestedClockTransport {
            info: FederationInfo,
            root: MerkleRootResponse,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for AttestedClockTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/info") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.info).unwrap(),
                    });
                }
                if url.contains("/v1/merkle/root/") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.root).unwrap(),
                    });
                }
                Ok(HttpResponse { status: 404, body: Vec::new() })
            }
            async fn post_json(&self, _u: &str, _b: &str) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse { status: 404, body: Vec::new() })
            }
        }

        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_p2pk_clock".into(),
            Arc::new(AttestedClockTransport {
                info: info.clone(),
                root,
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(2_000_000_000)), // Local clock ahead of locktime!
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );

        let (other_pk, _) = scruple_cash_core::generate_keypair_from_seed([0xAAu8; 32]);
        let lock = LockDescriptor::P2pk(P2pkLock {
            receiver_pk: other_pk,
            refund_pk: engine.user_lock_pk,
            locktime: 1_750_005_000, // > attested 1_750_000_000, < local 2_000_000_000
        });
        let tok = TokenV1 {
            version: TOKEN_VERSION_V1,
            suite_id: SUITE_PQ_STARK_BLAKE3,
            fed_id,
            gateway_url: "https://g0.mint.example".into(),
            memo: String::new(),
            notes: vec![CompactNote {
                tree_id: 1,
                leaf_index: 0,
                amount: 10_000,
                secret: [0x22u8; 32],
                lock_desc: Some(lock.to_bytes()),
            }],
        }
        .encode_string()
        .unwrap();

        let err = engine.reclaim_expired_p2pk(&tok).await.unwrap_err();
        assert!(
            err.to_string().contains("attested federation epoch time"),
            "must enforce locktime against attested epoch_timestamp, got: {err}"
        );
    }

    #[tokio::test]
    async fn claim_paid_mint_quote_succeeds_even_above_soft_cap_and_reallocates_on_tree_rotation() {
        let (mut info, sks) = make_test_3of4_with_keys(10);
        // Active tree rotated to 2 while pending mint quote still held uncommitted counter on tree 1!
        info.trees.active_tree_id = 2;
        let fed_id = info.federation_id;
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();

        // Create engine first so we can derive exact claim_pubkey and expected tree-2 output commitment!
        let probe_engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_mint_probe".into(),
            Arc::new(BftMockTransport {
                honest_info: info.clone(),
                lying_info: info.clone(),
                lying_url_prefix: "https://none.invalid".into(),
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        let (claim_pk, _) = derive_mint_claim_keypair(&probe_engine.master_seed, &fed_id, 0);
        let derived_t2 = probe_engine.derive_hd_output(&fed_id, 2, 0, 50_000).unwrap();
        let (root_t2, sub_t2) = build_valid_bucket0_subtree_and_root(
            &info,
            &sks,
            2,
            15,
            1_750_000_500,
            &[(0, derived_t2.commitment)],
        );

        let quote_digest = scruple_cash_core::compute_mint_quote_attestation_digest_for(
            &fed_id,
            "q_paid_1",
            "xsl1p...",
            50_000,
            1_750_003_600,
            Some(&claim_pk),
        );
        let quote = MintQuote {
            quote_id: "q_paid_1".into(),
            address: "xsl1p...".into(),
            amount_grains: 50_000,
            credited_grains: 50_000,
            state: MintQuoteState::Paid,
            expiry_unix: 1_750_003_600,
            monitor_until_unix: 1_752_000_000,
            confirmations: 3,
            required_confirmations: 3,
            l1_txid: None,
            additional_quote_ids: vec![],
            claim_pubkey: Some(claim_pk),
            guardian_sigs: sign_digest_quorum(&quote_digest, &sks, 3),
        };

        struct MintRotationTransport {
            info: FederationInfo,
            quote: MintQuote,
            root_t2: MerkleRootResponse,
            sub_t2: MerkleSubtreeResponse,
            seen_mint_tree_id: Arc<Mutex<Option<u32>>>,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for MintRotationTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/info") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.info).unwrap(),
                    });
                }
                if url.contains("/v1/mint/quote/xsl/") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.quote).unwrap(),
                    });
                }
                if url.contains("/v1/merkle/root/") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.root_t2).unwrap(),
                    });
                }
                if url.contains("/v1/merkle/subtree/") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.sub_t2).unwrap(),
                    });
                }
                Ok(HttpResponse { status: 404, body: Vec::new() })
            }
            async fn post_json(&self, url: &str, body: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/mint/xsl") {
                    let req: MintRequest = serde_json::from_str(body).unwrap();
                    *self.seen_mint_tree_id.lock().unwrap() = Some(req.tree_id);
                    let resp = MintResponse {
                        quote_id: req.quote_id,
                        tree_id: req.tree_id,
                        leaf_indices: vec![0],
                        new_root: self.root_t2.anchor_root,
                        epoch_id: self.root_t2.epoch_id,
                        epoch_timestamp: self.root_t2.epoch_timestamp,
                        guardian_sigs: self.root_t2.guardian_sigs.clone(),
                    };
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&resp).unwrap(),
                    });
                }
                Ok(HttpResponse { status: 404, body: Vec::new() })
            }
        }

        let seen_tid = Arc::new(Mutex::new(None));
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_mint_rot".into(),
            Arc::new(MintRotationTransport {
                info: info.clone(),
                quote: quote.clone(),
                root_t2,
                sub_t2,
                seen_mint_tree_id: seen_tid.clone(),
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_500)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 1_000, // Tiny soft cap < 50,000 paid deposit!
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );
        // Simulate uncommitted WAL allocation on retired tree 1 before rotation to tree 2.
        engine.state.pending_mint_quotes.insert(
            "q_paid_1".into(),
            PendingMintQuoteRecord {
                fed_id,
                quote,
                allocated_counter: Some((1, 0)),
                claim_key_index: Some(0),
                created_at: 1_750_000_000,
            },
        );

        let (note, _resp) = engine.claim_mint_quote(&fed_id, "q_paid_1").await.unwrap();
        assert_eq!(note.tree_id, 2, "must reallocate uncommitted paid mint onto active tree 2");
        assert_eq!(note.amount, 50_000, "soft cap must NOT block paid L1 deposit claim");
        assert_eq!(*seen_tid.lock().unwrap(), Some(2));
    }

    #[tokio::test]
    async fn cloned_wallet_mixed_spent_pending_melt_retains_wal_until_resolved() {
        let info = make_test_3of4_fed_info(100);
        let fed_id = info.federation_id;
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();
        let n1 = dummy_note(fed_id, 1, 0, 50_000);
        let n2 = dummy_note(fed_id, 1, 1, 50_000);
        let nf1 = n1.nullifier().unwrap();
        let nf2 = n2.nullifier().unwrap();

        struct MixedMeltConflictTransport {
            info: FederationInfo,
            nf1: Hash32,
            nf2: Hash32,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for MixedMeltConflictTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/info") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.info).unwrap(),
                    });
                }
                Ok(HttpResponse {
                    status: 409,
                    body: br#"{"code":4002,"detail":"nullifier conflict"}"#.to_vec(),
                })
            }
            async fn post_json(&self, url: &str, body: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/checkstate") {
                    let req: CheckStateRequest = serde_json::from_str(body).unwrap();
                    let states = req
                        .nullifiers
                        .iter()
                        .map(|nf| {
                            if *nf == self.nf1 {
                                NullifierState::Spent
                            } else if *nf == self.nf2 {
                                NullifierState::Pending
                            } else {
                                NullifierState::Unspent
                            }
                        })
                        .collect();
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&CheckStateResponse {
                            tree_id: req.tree_id,
                            states,
                            preimages: Vec::new(),
                        })
                        .unwrap(),
                    });
                }
                Ok(HttpResponse {
                    status: 409,
                    body: br#"{"code":4002,"detail":"nullifier conflict"}"#.to_vec(),
                })
            }
        }

        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_mixed_melt".into(),
            Arc::new(MixedMeltConflictTransport {
                info: info.clone(),
                nf1,
                nf2,
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );
        let mut n1_locked = n1.clone();
        n1_locked.state = EcashNoteState::PendingMelt { quote_id: "mq1".into() };
        let mut n2_locked = n2.clone();
        n2_locked.state = EcashNoteState::PendingMelt { quote_id: "mq1".into() };
        engine.state.notes = vec![n1_locked, n2_locked];
        engine.state.pending_melts.insert(
            "mq1".into(),
            PendingMeltRecord {
                quote_id: "mq1".into(),
                request_id: "melt_mix".into(),
                fed_id,
                in_tree_id: 1,
                out_tree_id: 1,
                target_address: "xsl1p...".into(),
                amount_grains: 95_000,
                fee_reserve_grains: 5_000,
                input_note_ids: vec![n1.id.clone(), n2.id.clone()],
                input_nullifiers: vec![nf1, nf2],
                pending_change_notes: vec![],
                pending_refund_note: None,
                refund_note_id: None,
                refund_lock_hash: None,
                refund_recovery_hint: None,
                out_commitments: vec![],
                bind_digest: [0u8; 32],
                recovery_hints: vec![],
                submitted: false,
                state: MeltState::Unpaid,
                speed: MeltSpeed::Batched,
                l1_txid: None,
                created_at: 1_750_000_000,
            },
        );

        let _ = engine.recover_pending().await.unwrap();
        // Mixed Spent + Pending MUST retain PendingMeltRecord so the Pending input is never orphaned!
        assert!(
            engine.state.pending_melts.contains_key("mq1"),
            "mixed Spent+Pending melt must retain WAL entry"
        );
    }

    #[tokio::test]
    async fn cors_proxy_ignored_on_native_and_validated_strictly() {
        let info = make_test_3of4_fed_info(100);
        let fed_id = info.federation_id;
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_cors_policy".into(),
            Arc::new(BftMockTransport {
                honest_info: info.clone(),
                lying_info: info.clone(),
                lying_url_prefix: "https://none.invalid".into(),
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: vec!["https://g0.mint.example".into()],
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );

        // SSRF / insecure HTTP CORS proxy rejected on Mainnet!
        assert!(engine
            .set_federation_cors_proxy(&fed_id, Some("http://proxy.example.com".into()))
            .await
            .is_err());
        assert!(engine
            .set_federation_cors_proxy(&fed_id, Some("https://127.0.0.1".into()))
            .await
            .is_err());
        // Valid HTTPS proxy accepted & persisted.
        engine
            .set_federation_cors_proxy(&fed_id, Some("https://cors.example.com/".into()))
            .await
            .unwrap();
        assert_eq!(
            engine.federation_rec(&fed_id).unwrap().cors_proxy_url.as_deref(),
            Some("https://cors.example.com")
        );
        // On native targets, build_request_url and effective_cors_proxy MUST ignore CORS proxies!
        #[cfg(not(target_arch = "wasm32"))]
        {
            assert_eq!(
                engine.effective_cors_proxy(Some("https://cors.example.com")),
                None
            );
            assert_eq!(
                ScrupleEcashEngine::<BftMockTransport, MemStorage, DummyProver, FixedClock>::build_request_url(
                    "https://g0.mint.example",
                    "/v1/info",
                    Some("https://cors.example.com")
                ),
                "https://g0.mint.example/v1/info"
            );
        }
    }

    #[tokio::test]
    async fn storage_load_falls_back_to_bak_on_corrupted_enc() {
        #[derive(Default)]
        struct BackupMemStorage {
            primary: std::sync::Mutex<BTreeMap<String, Vec<u8>>>,
            backup: std::sync::Mutex<BTreeMap<String, Vec<u8>>>,
            repaired_count: std::sync::atomic::AtomicUsize,
        }

        #[async_trait::async_trait(?Send)]
        impl ScrupleStorage for BackupMemStorage {
            async fn load_blob(&self, key: &str) -> ScrupleResult<Option<Vec<u8>>> {
                Ok(self.primary.lock().unwrap().get(key).cloned())
            }
            async fn save_blob(&self, key: &str, data: &[u8]) -> ScrupleResult<()> {
                let mut prim = self.primary.lock().unwrap();
                if let Some(prev) = prim.get(key).cloned() {
                    self.backup.lock().unwrap().insert(key.to_string(), prev);
                }
                prim.insert(key.to_string(), data.to_vec());
                Ok(())
            }
            async fn delete_blob(&self, key: &str) -> ScrupleResult<()> {
                self.primary.lock().unwrap().remove(key);
                self.backup.lock().unwrap().remove(key);
                Ok(())
            }
            async fn load_backup_blob(&self, key: &str) -> ScrupleResult<Option<Vec<u8>>> {
                Ok(self.backup.lock().unwrap().get(key).cloned())
            }
            async fn repair_primary_blob(&self, key: &str, data: &[u8]) -> ScrupleResult<()> {
                self.repaired_count.fetch_add(1, Ordering::Relaxed);
                self.primary.lock().unwrap().insert(key.to_string(), data.to_vec());
                Ok(())
            }
        }

        let storage = Arc::new(BackupMemStorage::default());
        let info = make_test_3of4_fed_info(100);
        let transport = Arc::new(BftMockTransport {
            honest_info: info.clone(),
            lying_info: info,
            lying_url_prefix: "https://none.invalid".into(),
        });

        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "ecash_bak_test".into(),
            Arc::clone(&transport),
            Arc::clone(&storage),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        assert!(!engine.had_existing_vault());

        // Write twice so `.bak` holds the v2 encrypted state with counter = 7.
        let mut hwms = BTreeMap::new();
        let fed_id = [0x42u8; 32];
        hwms.insert(format!("{}:0", hex::encode(fed_id)), 7u32);
        engine.apply_counter_hwms(&hwms, &BTreeMap::new()).await.unwrap();
        engine.save().await.unwrap();

        // Corrupt the primary `.enc` blob with flipped AEAD bytes!
        {
            let mut prim = storage.primary.lock().unwrap();
            let blob = prim.get_mut("ecash_bak_test").unwrap();
            let last = blob.len() - 1;
            blob[last] ^= 0xFF;
        }

        // Re-opening MUST automatically recover cleanly from `.bak` and repair primary!
        let recovered = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "ecash_bak_test".into(),
            transport,
            Arc::clone(&storage),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        assert!(recovered.had_existing_vault());
        assert_eq!(recovered.state.counters.peek(&fed_id, 0), 7);
        assert_eq!(storage.repaired_count.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn recent_issued_mint_quotes_discovers_supplemental_topup_without_reinsert_loop() {
        struct SupplementalTopupTransport {
            info: FederationInfo,
            base_quote: MintQuote,
            topup_quote: MintQuote,
            topup_issued_quote: MintQuote,
            issued_flag: std::sync::atomic::AtomicBool,
        }

        #[async_trait::async_trait(?Send)]
        impl ScrupleTransport for SupplementalTopupTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                let body = if url.ends_with("/v1/info") {
                    serde_json::to_vec(&self.info).unwrap()
                } else if url.ends_with("/v1/mint/quote/xsl/mq_base") {
                    serde_json::to_vec(&self.base_quote).unwrap()
                } else if url.ends_with("/v1/mint/quote/xsl/mq_base_ext_1") {
                    let q = if self.issued_flag.load(Ordering::SeqCst) {
                        &self.topup_issued_quote
                    } else {
                        &self.topup_quote
                    };
                    serde_json::to_vec(q).unwrap()
                } else {
                    return Ok(HttpResponse {
                        status: 404,
                        body: b"not found".to_vec(),
                    });
                };
                Ok(HttpResponse { status: 200, body })
            }
            async fn post_json(
                &self,
                _url: &str,
                _json_body: &str,
            ) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse {
                    status: 500,
                    body: b"unexpected post".to_vec(),
                })
            }
        }

        let (info, sks) = make_test_3of4_with_keys(100);
        let fed_id = info.federation_id;
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();
        let base_digest = scruple_cash_core::compute_mint_quote_attestation_digest_for(
            &fed_id,
            "mq_base",
            "xsl1pbase",
            50_000,
            1_750_003_600,
            None,
        );
        let base_quote = MintQuote {
            quote_id: "mq_base".into(),
            address: "xsl1pbase".into(),
            amount_grains: 50_000,
            state: MintQuoteState::Issued,
            expiry_unix: 1_750_003_600,
            monitor_until_unix: 1_752_592_000,
            confirmations: 6,
            required_confirmations: 6,
            l1_txid: None,
            credited_grains: 50_000,
            guardian_sigs: sign_digest_quorum(&base_digest, &sks, 3),
            additional_quote_ids: vec!["mq_base_ext_1".into(), "mq_base_ext_done".into()],
            claim_pubkey: None,
        };
        let topup_digest = scruple_cash_core::compute_mint_quote_attestation_digest_for(
            &fed_id,
            "mq_base_ext_1",
            "xsl1pbase",
            25_000,
            1_750_003_600,
            None,
        );
        let topup_quote = MintQuote {
            quote_id: "mq_base_ext_1".into(),
            address: "xsl1pbase".into(),
            amount_grains: 25_000,
            state: MintQuoteState::SeenMempool,
            expiry_unix: 1_750_003_600,
            monitor_until_unix: 1_752_592_000,
            confirmations: 1,
            required_confirmations: 6,
            l1_txid: None,
            credited_grains: 25_000,
            guardian_sigs: sign_digest_quorum(&topup_digest, &sks, 3),
            additional_quote_ids: vec![],
            claim_pubkey: None,
        };
        let topup_issued_quote = MintQuote {
            state: MintQuoteState::Issued,
            ..topup_quote.clone()
        };

        let transport = Arc::new(SupplementalTopupTransport {
            info: info.clone(),
            base_quote,
            topup_quote,
            topup_issued_quote,
            issued_flag: std::sync::atomic::AtomicBool::new(false),
        });
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_topup_discovery".into(),
            Arc::clone(&transport),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );
        engine.state.recent_issued_mint_quotes.insert(
            "mq_base".into(),
            IssuedMintQuoteRef {
                quote_id: "mq_base".into(),
                fed_id,
                issued_at: 1_750_000_000,
                monitor_until_unix: 1_752_592_000,
                claim_key_index: Some(3),
            },
        );

        // First recovery pass MUST discover `mq_base_ext_1` (SeenMempool) and inherit `claim_key_index = Some(3)`!
        let _ = engine.recover_pending().await.unwrap();
        let discovered = engine
            .state
            .pending_mint_quotes
            .get("mq_base_ext_1")
            .expect("supplemental top-up quote must be discovered from recent_issued_mint_quotes");
        assert_eq!(discovered.claim_key_index, Some(3));
        assert_eq!(discovered.quote.amount_grains, 25_000);

        // Once supplemental quote is Issued and removed from pending, polling `mq_base` MUST NOT re-insert it!
        engine.state.pending_mint_quotes.remove("mq_base_ext_1");
        transport.issued_flag.store(true, Ordering::SeqCst);
        let _ = engine.recover_pending().await.unwrap();
        assert!(
            !engine.state.pending_mint_quotes.contains_key("mq_base_ext_1"),
            "already-Issued supplemental quote must not cause an infinite re-insert loop"
        );
    }

    #[test]
    fn migrate_retired_notes_piggybacks_dust_notes() {
        let info = make_test_3of4_fed_info(100);
        let fed_id = info.federation_id;
        // 5 retired notes on tree 0 (active tree is 1): 4 dust notes of 1 grain each
        // (individually <= swap_fee=1) plus 1 large note of 10_000 grains.
        // Without M12 dust-piggyback packing, all 4 dust notes would sit below `swap_fee`!
        let mut retired_notes: Vec<EcashNote> = Vec::new();
        for (idx, amt) in [1u64, 1, 1, 1, 10_000].into_iter().enumerate() {
            let mut secret = [0u8; 32];
            secret[0] = (idx as u8) + 1;
            retired_notes.push(EcashNote {
                id: format!("ret_{idx}"),
                fed_id,
                tree_id: 0,
                leaf_index: idx as u32,
                amount: amt,
                lock_hash: BEARER_LOCK_HASH,
                lock_desc: None,
                secret,
                hd_counter: Some(idx as u32),
                state: EcashNoteState::Unspent,
                cached_path: None,
                cached_anchor_root: None,
            });
        }
        let batches = pack_m12_migration_batches(retired_notes);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].len(), 4);
        assert_eq!(batches[0][0].amount, 10_000);
        assert_eq!(batches[0][1].amount, 1);
        assert_eq!(batches[0][2].amount, 1);
        assert_eq!(batches[0][3].amount, 1);
        let first_sum: u64 = batches[0].iter().map(|n| n.amount).sum();
        assert_eq!(first_sum, 10_003);
        assert!(first_sum > info.fees.swap_fee_grains);
    }

    #[test]
    fn p1_38_verify_merkle_root_rejects_cross_tree_retired_and_pruned_roots() {
        use crate::ecash::attest::verify_merkle_root_response;
        use scruple_cash_core::{RetiredTreeInfo, TreeState};

        let (mut info, sks) = make_test_3of4_with_keys(10);
        // Active tree is 1; register tree 0 as a known retired tree.
        info.trees.retired_trees.push(RetiredTreeInfo {
            tree_id: 0,
            final_root: [0x11; 32],
            leaf_count: 1,
            retired_at_epoch: 5,
            sunset_unix: 1_800_000_000,
        });

        let (active_root, _) =
            build_valid_bucket0_subtree_and_root(&info, &sks, 1, 12, 1_750_000_100, &[]);
        assert!(verify_merkle_root_response(&info, &active_root, Some(1), true, None, None).is_ok());

        // Cross-tree substitution: valid signed root for tree 0 rejected when expecting tree 1.
        let (mut retired_root, _) =
            build_valid_bucket0_subtree_and_root(&info, &sks, 0, 12, 1_750_000_100, &[]);
        retired_root.state = TreeState::Retired;
        assert!(
            verify_merkle_root_response(&info, &retired_root, Some(1), true, None, None).is_err(),
            "cross-tree root substitution must be rejected"
        );
        // Retired root rejected when `require_active == true`, accepted when explicitly querying retired tree 0.
        assert!(
            verify_merkle_root_response(&info, &retired_root, Some(0), true, None, None).is_err(),
            "retired root must be rejected when require_active is true"
        );
        assert!(
            verify_merkle_root_response(&info, &retired_root, Some(0), false, None, None).is_ok()
        );

        // Active tree claiming Retired state must be rejected even if `require_active == false`.
        let mut active_claimed_retired = active_root.clone();
        active_claimed_retired.state = TreeState::Retired;
        assert!(
            verify_merkle_root_response(&info, &active_claimed_retired, Some(1), false, None, None)
                .is_err(),
            "active tree root with Retired state must be rejected"
        );

        // Pruned root must always be rejected.
        let mut pruned_root = retired_root.clone();
        pruned_root.state = TreeState::Pruned;
        assert!(
            verify_merkle_root_response(&info, &pruned_root, Some(0), false, None, None).is_err(),
            "pruned tree root must be rejected"
        );

        // Unknown tree_id (not active and not in retired_trees) must be rejected.
        let (unknown_root, _) =
            build_valid_bucket0_subtree_and_root(&info, &sks, 99, 12, 1_750_000_100, &[]);
        assert!(
            verify_merkle_root_response(&info, &unknown_root, None, false, None, None).is_err(),
            "unknown tree_id must be rejected"
        );
    }

    #[tokio::test]
    async fn p1_36_melt_post_wal_transport_and_5xx_errors_wrap_outcome_ambiguous() {
        use std::sync::atomic::AtomicBool;

        let (info, sks) = make_test_3of4_with_keys(10);
        let fed_id = info.federation_id;
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();
        let n1 = dummy_note(fed_id, 1, 0, 50_000);
        let cm1 = n1.commitment().unwrap();
        let (root, subtree) =
            build_valid_bucket0_subtree_and_root(&info, &sks, 1, 12, 1_750_000_100, &[(0, cm1)]);
        let target_addr = scruple_cash_core::format_address_bech32m(
            Network::Mainnet,
            scruple_cash_core::ADDR_VERSION_SQISIGN_L1,
            &[0x44; 32],
        );
        let quote = MeltQuote {
            quote_id: "mq_ambig".into(),
            address: target_addr.clone(),
            amount_grains: 40_000,
            fee_reserve_grains: 2_000,
            speed: MeltSpeed::Batched,
            state: MeltState::Unpaid,
            expiry_unix: 1_750_003_600,
            l1_txid: None,
            change_leaf_indices: vec![],
            refund_leaf_index: None,
            confirmations: 0,
            required_confirmations: 3,
            guardian_sigs: vec![],
        };

        struct AmbiguousMeltTransport {
            info: FederationInfo,
            root: MerkleRootResponse,
            subtree: MerkleSubtreeResponse,
            quote: MeltQuote,
            return_503: AtomicBool,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for AmbiguousMeltTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/info") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.info).unwrap(),
                    });
                }
                if url.contains("/v1/merkle/root/") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.root).unwrap(),
                    });
                }
                if url.contains("/v1/merkle/subtree/") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.subtree).unwrap(),
                    });
                }
                if url.contains("/v1/melt/quote/xsl/") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.quote).unwrap(),
                    });
                }
                Ok(HttpResponse { status: 404, body: Vec::new() })
            }
            async fn post_json(&self, url: &str, body: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/checkstate") {
                    let req: CheckStateRequest = serde_json::from_str(body).unwrap();
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&CheckStateResponse {
                            tree_id: req.tree_id,
                            states: vec![NullifierState::Unspent; req.nullifiers.len()],
                            preimages: Vec::new(),
                        })
                        .unwrap(),
                    });
                }
                if url.ends_with("/v1/melt/quote/xsl") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.quote).unwrap(),
                    });
                }
                if url.ends_with("/v1/melt/xsl") {
                    if self.return_503.load(Ordering::SeqCst) {
                        return Ok(HttpResponse {
                            status: 503,
                            body: br#"{"code":5000,"detail":"gateway unavailable"}"#.to_vec(),
                        });
                    }
                    return Err(TransportError::Timeout("connection dropped after melt POST".into()));
                }
                Ok(HttpResponse { status: 404, body: Vec::new() })
            }
        }

        let transport = Arc::new(AmbiguousMeltTransport {
            info: info.clone(),
            root,
            subtree,
            quote,
            return_503: AtomicBool::new(false),
        });
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_p1_36_melt".into(),
            Arc::clone(&transport),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_100)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );
        engine.state.notes = vec![n1];

        let err_timeout = engine
            .melt_to_l1(&fed_id, &target_addr, 40_000, MeltSpeed::Batched)
            .await
            .unwrap_err();
        assert!(
            matches!(
                err_timeout,
                ScrupleError::OutcomeAmbiguous {
                    recovery_ref: Some(ref q),
                    ..
                } if q == "mq_ambig"
            ),
            "post-WAL transport timeout must wrap in OutcomeAmbiguous, got: {err_timeout:?}"
        );
        assert!(engine.state.pending_melts.contains_key("mq_ambig"));

        // 5xx retry on the persisted WAL record must also wrap in OutcomeAmbiguous.
        transport.return_503.store(true, Ordering::SeqCst);
        let err_503 = engine.execute_pending_melt("mq_ambig").await.unwrap_err();
        assert!(
            matches!(
                err_503,
                ScrupleError::OutcomeAmbiguous {
                    recovery_ref: Some(ref q),
                    ..
                } if q == "mq_ambig"
            ),
            "post-WAL 5xx must wrap in OutcomeAmbiguous, got: {err_503:?}"
        );
    }

    #[tokio::test]
    async fn p1_37_recover_pending_melt_reconciles_partial_conflict_and_preserves_committed_quote() {
        let info = make_test_3of4_fed_info(100);
        let fed_id = info.federation_id;
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();
        let n1 = dummy_note(fed_id, 1, 0, 50_000);
        let n2 = dummy_note(fed_id, 1, 1, 50_000);
        let n3 = dummy_note(fed_id, 1, 2, 60_000);
        let nf1 = n1.nullifier().unwrap();
        let nf2 = n2.nullifier().unwrap();
        let nf3 = n3.nullifier().unwrap();

        let make_quote = |qid: &str, state: MeltState| MeltQuote {
            quote_id: qid.to_string(),
            address: "xsl1p...".into(),
            amount_grains: 50_000,
            fee_reserve_grains: 5_000,
            speed: MeltSpeed::Batched,
            state,
            expiry_unix: 1_750_003_600,
            l1_txid: None,
            change_leaf_indices: vec![],
            refund_leaf_index: None,
            confirmations: 0,
            required_confirmations: 3,
            guardian_sigs: vec![],
        };

        struct MeltReconcileTransport {
            info: FederationInfo,
            q_partial: MeltQuote,
            q_committed: MeltQuote,
            nf1: Hash32,
            nf3: Hash32,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for MeltReconcileTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/info") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.info).unwrap(),
                    });
                }
                if url.ends_with("/v1/melt/quote/xsl/mq_partial") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.q_partial).unwrap(),
                    });
                }
                if url.ends_with("/v1/melt/quote/xsl/mq_committed") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.q_committed).unwrap(),
                    });
                }
                Ok(HttpResponse { status: 404, body: Vec::new() })
            }
            async fn post_json(&self, url: &str, body: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/checkstate") {
                    let req: CheckStateRequest = serde_json::from_str(body).unwrap();
                    let states = req
                        .nullifiers
                        .iter()
                        .map(|nf| {
                            if *nf == self.nf1 || *nf == self.nf3 {
                                NullifierState::Spent
                            } else {
                                NullifierState::Unspent
                            }
                        })
                        .collect();
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&CheckStateResponse {
                            tree_id: req.tree_id,
                            states,
                            preimages: Vec::new(),
                        })
                        .unwrap(),
                    });
                }
                Ok(HttpResponse {
                    status: 409,
                    body: br#"{"code":4002,"detail":"nullifier conflict"}"#.to_vec(),
                })
            }
        }

        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_p1_37_melt".into(),
            Arc::new(MeltReconcileTransport {
                info: info.clone(),
                q_partial: make_quote("mq_partial", MeltState::Unpaid),
                q_committed: make_quote("mq_committed", MeltState::Pending),
                nf1,
                nf3,
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );
        let mut n1_locked = n1.clone();
        n1_locked.state = EcashNoteState::PendingMelt { quote_id: "mq_partial".into() };
        let mut n2_locked = n2.clone();
        n2_locked.state = EcashNoteState::PendingMelt { quote_id: "mq_partial".into() };
        let mut n3_locked = n3.clone();
        n3_locked.state = EcashNoteState::PendingMelt { quote_id: "mq_committed".into() };
        engine.state.notes = vec![n1_locked, n2_locked, n3_locked];

        engine.state.pending_melts.insert(
            "mq_partial".into(),
            PendingMeltRecord {
                quote_id: "mq_partial".into(),
                request_id: "melt_partial".into(),
                fed_id,
                in_tree_id: 1,
                out_tree_id: 1,
                target_address: "xsl1p...".into(),
                amount_grains: 95_000,
                fee_reserve_grains: 5_000,
                input_note_ids: vec![n1.id.clone(), n2.id.clone()],
                input_nullifiers: vec![nf1, nf2],
                pending_change_notes: vec![],
                pending_refund_note: None,
                refund_note_id: None,
                refund_lock_hash: None,
                refund_recovery_hint: None,
                out_commitments: vec![],
                bind_digest: [0u8; 32],
                recovery_hints: vec![],
                submitted: false,
                state: MeltState::Unpaid,
                speed: MeltSpeed::Batched,
                l1_txid: None,
                created_at: 1_750_000_000,
            },
        );
        engine.state.pending_melts.insert(
            "mq_committed".into(),
            PendingMeltRecord {
                quote_id: "mq_committed".into(),
                request_id: "melt_committed".into(),
                fed_id,
                in_tree_id: 1,
                out_tree_id: 1,
                target_address: "xsl1p...".into(),
                amount_grains: 55_000,
                fee_reserve_grains: 5_000,
                input_note_ids: vec![n3.id.clone()],
                input_nullifiers: vec![nf3],
                pending_change_notes: vec![],
                pending_refund_note: None,
                refund_note_id: None,
                refund_lock_hash: None,
                refund_recovery_hint: None,
                out_commitments: vec![],
                bind_digest: [0u8; 32],
                recovery_hints: vec![],
                submitted: false,
                state: MeltState::Unpaid,
                speed: MeltSpeed::Batched,
                l1_txid: None,
                created_at: 1_750_000_000,
            },
        );

        let _ = engine.recover_pending().await.unwrap();

        // Partial conflict on Unpaid quote: Spent note marked Spent, Unspent note freed (NOT trapped!), WAL cleared.
        assert!(!engine.state.pending_melts.contains_key("mq_partial"));
        assert_eq!(
            engine.state.notes.iter().find(|n| n.id == n1.id).unwrap().state,
            EcashNoteState::Spent
        );
        assert_eq!(
            engine.state.notes.iter().find(|n| n.id == n2.id).unwrap().state,
            EcashNoteState::Unspent,
            "unspent note in partial melt conflict must be returned to Unspent"
        );

        // Committed quote (Pending on server): MUST be promoted to `submitted = true`, NOT dropped!
        let committed = engine
            .state
            .pending_melts
            .get("mq_committed")
            .expect("committed melt quote must be retained for poll_melt finalization");
        assert!(committed.submitted);
    }

    #[tokio::test]
    async fn p1_121_deterministic_send_secret_1to1_hints_and_outbox_restore() {
        use scruple_cash_core::{
            derive_note_secret, encrypt_recovery_hint, MonotonicCounterTracker, RestoreHintEntry,
            RestoreRequest, RestoreResponse, SwapRequest,
        };

        let (info, sks) = make_test_3of4_with_keys(10);
        let fed_id = info.federation_id;
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();
        let n0 = dummy_note(fed_id, 1, 0, 50_000);
        let cm0 = n0.commitment().unwrap();
        let (init_root, init_sub) =
            build_valid_bucket0_subtree_and_root(&info, &sks, 1, 12, 1_750_000_100, &[(0, cm0)]);

        struct SendRestoreTransport {
            info: FederationInfo,
            sks: Vec<ml_dsa_65::PrivateKey>,
            root: Mutex<MerkleRootResponse>,
            subtree: Mutex<MerkleSubtreeResponse>,
            leaves: Mutex<Vec<(u32, Hash32)>>,
            hints: Mutex<Vec<RestoreHintEntry>>,
            captured_swap: Mutex<Option<SwapRequest>>,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for SendRestoreTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/info") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.info).unwrap(),
                    });
                }
                if url.contains("/v1/merkle/root/") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&*self.root.lock().unwrap()).unwrap(),
                    });
                }
                if url.contains("/v1/merkle/subtree/") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&*self.subtree.lock().unwrap()).unwrap(),
                    });
                }
                Ok(HttpResponse { status: 404, body: Vec::new() })
            }
            async fn post_json(&self, url: &str, body: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/checkstate") {
                    let req: CheckStateRequest = serde_json::from_str(body).unwrap();
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&CheckStateResponse {
                            tree_id: req.tree_id,
                            states: vec![NullifierState::Unspent; req.nullifiers.len()],
                            preimages: Vec::new(),
                        })
                        .unwrap(),
                    });
                }
                if url.ends_with("/v1/swap") {
                    let req: SwapRequest = serde_json::from_str(body).unwrap();
                    *self.captured_swap.lock().unwrap() = Some(req.clone());
                    let mut leaves = self.leaves.lock().unwrap();
                    let mut hints = self.hints.lock().unwrap();
                    let mut assigned = Vec::with_capacity(req.out_commitments.len());
                    for (idx, cm) in req.out_commitments.iter().enumerate() {
                        let leaf_index = leaves.len() as u32;
                        leaves.push((leaf_index, *cm));
                        assigned.push(leaf_index);
                        if let Some(h) = req.recovery_hints.get(idx) {
                            hints.push(RestoreHintEntry {
                                tag: h.tag,
                                tree_id: req.out_tree_id,
                                leaf_index,
                                ciphertext: h.ciphertext.clone(),
                            });
                        }
                    }
                    let next_epoch = self.root.lock().unwrap().epoch_id + 1;
                    let (new_root, new_sub) = build_valid_bucket0_subtree_and_root(
                        &self.info,
                        &self.sks,
                        req.out_tree_id,
                        next_epoch,
                        1_750_000_200,
                        &leaves,
                    );
                    let resp = SwapResponse {
                        request_id: req.request_id,
                        out_tree_id: req.out_tree_id,
                        leaf_indices: assigned,
                        new_root: new_root.anchor_root,
                        epoch_id: new_root.epoch_id,
                        epoch_timestamp: new_root.epoch_timestamp,
                        guardian_sigs: new_root.guardian_sigs.clone(),
                    };
                    *self.root.lock().unwrap() = new_root;
                    *self.subtree.lock().unwrap() = new_sub;
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&resp).unwrap(),
                    });
                }
                if url.ends_with("/v1/restore") {
                    let req: RestoreRequest = serde_json::from_str(body).unwrap();
                    let matched: Vec<RestoreHintEntry> = self
                        .hints
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|h| req.hint_tags.contains(&h.tag))
                        .cloned()
                        .collect();
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&RestoreResponse { hints: matched }).unwrap(),
                    });
                }
                Ok(HttpResponse { status: 404, body: Vec::new() })
            }
        }

        let transport = Arc::new(SendRestoreTransport {
            info: info.clone(),
            sks: sks.clone(),
            root: Mutex::new(init_root),
            subtree: Mutex::new(init_sub),
            leaves: Mutex::new(vec![(0, cm0)]),
            hints: Mutex::new(Vec::new()),
            captured_swap: Mutex::new(None),
        });

        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_p1_121_send".into(),
            Arc::clone(&transport),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_100)),
        )
        .await
        .unwrap();

        // 1. Verify exact SIP-0002 domain separation and deterministic derivation.
        let expected_send_0 = derive_send_note_secret(&engine.master_seed, &fed_id, 1, 0);
        let owned_0 = derive_note_secret(&engine.master_seed, &fed_id, 1, 0);
        assert_ne!(*expected_send_0, *owned_0);
        let mut h = blake3::Hasher::new();
        h.update(b"scruple-ecash-send-secret-v1");
        h.update(engine.master_seed.as_ref());
        h.update(&fed_id);
        h.update(&1u32.to_le_bytes());
        h.update(&0u32.to_le_bytes());
        assert_eq!(*expected_send_0, *h.finalize().as_bytes());

        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: urls.clone(),
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );
        engine.state.notes = vec![n0];

        // 2. Send 20_000 grains (fee = 10, change = 29_990) and verify 1-to-1 recovery hints.
        let send_res = engine.send_bearer(&fed_id, 20_000, "coffee").await.unwrap();
        assert_eq!(
            send_res.outgoing_id.as_deref(),
            Some(engine.state.outgoing_tokens[0].id.as_str())
        );
        let captured = transport.captured_swap.lock().unwrap().clone().unwrap();
        assert_eq!(captured.out_commitments.len(), 2);
        assert_eq!(
            captured.recovery_hints.len(),
            2,
            "send swap must attach 1-to-1 recovery_hints for both change and outgoing recipient note"
        );
        assert_eq!(engine.state.send_counters.peek(&fed_id, 1), 1);
        let decoded = TokenV1::decode_string(&send_res.token).unwrap();
        assert_eq!(decoded.notes[0].secret, *expected_send_0);

        // 3. Also store a locked outgoing send at send_counter=1 to ensure restore advances
        //    send_counters across locked sends without adding non-bearer notes to Outbox.
        let locked_secret_1 = derive_send_note_secret(&engine.master_seed, &fed_id, 1, 1);
        let non_bearer_lock = [0xAA; 32];
        let locked_hint = encrypt_recovery_hint(&locked_secret_1, 5_000, &non_bearer_lock).unwrap();
        let locked_cm = compute_commitment(
            &fed_id,
            1,
            5_000,
            &non_bearer_lock,
            &compute_note_id(&locked_secret_1),
        )
        .unwrap();
        {
            let mut leaves = transport.leaves.lock().unwrap();
            let leaf_idx = leaves.len() as u32;
            leaves.push((leaf_idx, locked_cm));
            transport.hints.lock().unwrap().push(RestoreHintEntry {
                tag: locked_hint.tag,
                tree_id: 1,
                leaf_index: leaf_idx,
                ciphertext: locked_hint.ciphertext,
            });
            let (new_root, new_sub) = build_valid_bucket0_subtree_and_root(
                &info,
                &sks,
                1,
                14,
                1_750_000_300,
                &leaves,
            );
            *transport.root.lock().unwrap() = new_root;
            *transport.subtree.lock().unwrap() = new_sub;
        }

        // 4. Fresh device BIP-39 restore from GOLDEN_24W recovers change into `notes`
        //    and unclaimed bearer send strictly into `outgoing_tokens` (Outbox), NEVER `notes`!
        let mut restored = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_p1_121_restored".into(),
            Arc::clone(&transport),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_400)),
        )
        .await
        .unwrap();
        restored.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );

        let summary = restored.restore_federation(&fed_id, 16).await.unwrap();
        assert_eq!(summary.unspent_notes_restored, 1);
        assert_eq!(summary.unclaimed_sent_tokens_restored, 1);
        assert_eq!(summary.unclaimed_sent_grains, 20_000);
        assert_eq!(restored.state.notes.len(), 1);
        assert_eq!(
            restored.state.notes[0].amount, 29_990,
            "only owned HD change must be restored into spendable notes"
        );
        assert_eq!(
            restored.state.outgoing_tokens.len(),
            1,
            "unclaimed bearer send must be restored into Outbox (and locked send excluded)"
        );
        let out = &restored.state.outgoing_tokens[0];
        assert_eq!(out.status, OutgoingTokenStatus::Unclaimed);
        assert_eq!(out.amount_grains, 20_000);
        let out_decoded = TokenV1::decode_string(&out.token).unwrap();
        assert_eq!(out_decoded.notes[0].secret, *expected_send_0);
        assert_eq!(
            restored.state.send_counters.peek(&fed_id, 1),
            1 + 1 + MonotonicCounterTracker::RESTORE_SAFETY_MARGIN,
            "send_counters must advance past max discovered send counter (incl. locked) + safety margin"
        );
    }

    #[tokio::test]
    async fn scr10_join_federation_pinned_aborts_before_persisting_and_uses_full_url_slice() {
        let (honest_info, honest_sks) = make_test_3of4_with_keys(100);
        let (rogue_info, _rogue_sks) = make_test_3of4_with_keys(100);
        let honest_fed_id = honest_info.federation_id;
        assert_ne!(honest_fed_id, rogue_info.federation_id);

        let (honest_root, _) = build_valid_bucket0_subtree_and_root(
            &honest_info,
            &honest_sks,
            honest_info.trees.active_tree_id,
            12,
            1_750_000_200,
            &[],
        );

        struct PinnedJoinTransport {
            rogue_url: String,
            rogue_info: FederationInfo,
            honest_info: FederationInfo,
            honest_root: MerkleRootResponse,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for PinnedJoinTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/info") {
                    let info = if url.starts_with(&self.rogue_url) {
                        &self.rogue_info
                    } else {
                        &self.honest_info
                    };
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(info).unwrap(),
                    });
                }
                if url.contains("/v1/merkle/root/") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.honest_root).unwrap(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    body: vec![],
                })
            }
            async fn post_json(&self, _u: &str, _b: &str) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse {
                    status: 404,
                    body: vec![],
                })
            }
        }

        let transport = Arc::new(PinnedJoinTransport {
            rogue_url: "https://rogue.mint.example".into(),
            rogue_info: rogue_info.clone(),
            honest_info: honest_info.clone(),
            honest_root,
        });
        let storage = Arc::new(MemStorage::default());
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_scr10".into(),
            Arc::clone(&transport),
            Arc::clone(&storage),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_500)),
        )
        .await
        .unwrap();

        // 1. Rogue URL alone with pinned `expected_fed_id = honest_fed_id` MUST abort BEFORE
        //    mutating `self.state.federations` OR persisting anything to encrypted storage!
        let err = engine
            .join_federation_pinned(
                &["https://rogue.mint.example".into()],
                None,
                Some(&honest_fed_id),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ScrupleError::InvalidFederation(_)));
        assert!(engine.state.federations.is_empty());
        assert!(
            storage.0.lock().unwrap().is_empty(),
            "rogue mismatch must never write to encrypted vault"
        );

        // 2. Passing the full URL slice `[rogue_url, honest_g0, ...]` skips the rogue bootstrap
        //    URL and joins the pinned honest federation cleanly!
        let mut full_urls = vec!["https://rogue.mint.example".to_string()];
        full_urls.extend(honest_info.custody.guardians.iter().map(|g| g.url.clone()));
        let joined = engine
            .join_federation_pinned(&full_urls, None, Some(&honest_fed_id))
            .await
            .unwrap();
        assert_eq!(joined.federation_id, honest_fed_id);
        assert!(engine.state.federations.contains_key(&hex::encode(honest_fed_id)));
        assert!(!storage.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn scr05_max_withdrawable_quote_applies_2x_reserve_for_immediate_melt() {
        let info = make_test_3of4_fed_info(100);
        // `make_test_3of4_fed_info` sets `min_melt_fee_reserve_grains = 2_000`, `min_melt_grains = 5_000`.
        let fed_id = info.federation_id;
        let transport = Arc::new(BftMockTransport {
            honest_info: info.clone(),
            lying_info: info.clone(),
            lying_url_prefix: "https://none.invalid".into(),
        });
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_scr05".into(),
            transport,
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: vec!["https://g0.mint.example".into()],
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );

        // Balance = 50_000: Batched reserves 2_000 -> 48_000; Immediate reserves 4_000 -> 46_000.
        engine.state.notes = vec![dummy_note(fed_id, 1, 0, 50_000)];
        let batched = engine.max_withdrawable_quote(&fed_id, MeltSpeed::Batched);
        let immediate = engine.max_withdrawable_quote(&fed_id, MeltSpeed::Immediate);
        assert_eq!(batched.estimated_fee_grains, 2_000);
        assert_eq!(batched.max_grains, 48_000);
        assert_eq!(immediate.estimated_fee_grains, 4_000);
        assert_eq!(immediate.max_grains, 46_000);

        // Boundary balance = 8_000: Batched -> 6_000 (>= 5_000 min); Immediate -> 4_000 (< 5_000 -> 0).
        engine.state.notes = vec![dummy_note(fed_id, 1, 0, 8_000)];
        let batched_edge = engine.max_withdrawable_quote(&fed_id, MeltSpeed::Batched);
        let imm_edge = engine.max_withdrawable_quote(&fed_id, MeltSpeed::Immediate);
        assert_eq!(batched_edge.max_grains, 6_000);
        assert_eq!(imm_edge.max_grains, 0);
        assert_eq!(imm_edge.estimated_fee_grains, 4_000);
    }

    #[tokio::test]
    async fn scr08_quorum_digest_ignores_mutable_urls_and_mid_rotation_blocks_byzantine_hijack() {
        use crate::ecash::attest::federation_info_quorum_digest_with_trees;

        let mut base = make_test_3of4_fed_info(100);
        let mut alt_urls = base.clone();
        alt_urls.custody.guardians[0].url = "https://mirror-g0.mint.example".into();
        alt_urls.custody.guardians[1].url = "https://mirror-g1.mint.example".into();
        assert_eq!(
            federation_info_quorum_digest_with_trees(&base, true),
            federation_info_quorum_digest_with_trees(&alt_urls, true),
            "mutable guardian URLs must not split /v1/info quorum digests"
        );

        // Mid-rotation scenario (3-of-4, f=1, f+1=2):
        // g0 & g1 already rotated to active_tree_id = 2, g2 still at 1, Byzantine g3 advertises 999!
        base.trees.active_tree_id = 1;
        let mut rotated = base.clone();
        rotated.trees.active_tree_id = 2;
        let mut byzantine = base.clone();
        byzantine.trees.active_tree_id = 999;

        struct MidRotationTransport {
            by_prefix: Vec<(String, FederationInfo)>,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for MidRotationTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                for (prefix, info) in &self.by_prefix {
                    if url.starts_with(prefix) {
                        return Ok(HttpResponse {
                            status: 200,
                            body: serde_json::to_vec(info).unwrap(),
                        });
                    }
                }
                Ok(HttpResponse {
                    status: 503,
                    body: vec![],
                })
            }
            async fn post_json(&self, _u: &str, _b: &str) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse {
                    status: 404,
                    body: vec![],
                })
            }
        }

        let urls: Vec<String> = base.custody.guardians.iter().map(|g| g.url.clone()).collect();
        let transport = Arc::new(MidRotationTransport {
            by_prefix: vec![
                (urls[0].clone(), rotated.clone()),
                (urls[1].clone(), rotated.clone()),
                (urls[2].clone(), base.clone()),
                (urls[3].clone(), byzantine.clone()),
            ],
        });
        let engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_scr08_ok".into(),
            transport,
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        let chosen = engine
            .fetch_quorum_federation_info(&urls, None, Some(&base.federation_id))
            .await
            .unwrap();
        assert_eq!(
            chosen.trees.active_tree_id, 2,
            "f+1=2 honest consensus must win over single Byzantine active_tree_id=999"
        );

        // 1-1-1 split (only 3 guardians respond: tree 1, tree 2, Byzantine tree 999) MUST reject!
        let split_transport = Arc::new(MidRotationTransport {
            by_prefix: vec![
                (urls[0].clone(), rotated),
                (urls[1].clone(), base.clone()),
                (urls[2].clone(), byzantine),
            ],
        });
        let split_engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_scr08_split".into(),
            split_transport,
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        assert!(
            split_engine
                .fetch_quorum_federation_info(&urls, None, Some(&base.federation_id))
                .await
                .is_err(),
            "1-1-1 tree split (< f+1 support) must fail closed instead of letting Byzantine tiebreak win"
        );
    }

    #[tokio::test]
    async fn scr06_restore_handles_split_vote_cumulative_claim_counters_and_reconcile_checkstate() {
        use scruple_cash_core::{
            derive_note_secret, encrypt_recovery_hint, MonotonicCounterTracker, RestoreHintEntry,
            RestoreResponse, RetiredTreeInfo, TreeState,
        };

        let (mut info, sks) = make_test_3of4_with_keys(10);
        let fed_id = info.federation_id;
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();

        // Derive notes across TWO trees (retired tree 0 at counter 2, active tree 1 at counters 0 and 3).
        let seed_m = parse_mnemonic_24(GOLDEN_24W).unwrap();
        let master = mnemonic_to_master_seed(&seed_m, "");
        let sec_t0_c2 = derive_note_secret(&master, &fed_id, 0, 2);
        let sec_t1_c0 = derive_note_secret(&master, &fed_id, 1, 0);
        let sec_t1_c3 = derive_note_secret(&master, &fed_id, 1, 3);

        let cm_t0_c2 = compute_commitment(&fed_id, 0, 11_000, &BEARER_LOCK_HASH, &compute_note_id(&sec_t0_c2)).unwrap();
        let cm_t1_c0 = compute_commitment(&fed_id, 1, 22_000, &BEARER_LOCK_HASH, &compute_note_id(&sec_t1_c0)).unwrap();
        let cm_t1_c3 = compute_commitment(&fed_id, 1, 33_000, &BEARER_LOCK_HASH, &compute_note_id(&sec_t1_c3)).unwrap();
        let nf_t1_c0 = compute_nullifier(&fed_id, 1, &cm_t1_c0, &sec_t1_c0);
        let nf_t1_c3 = compute_nullifier(&fed_id, 1, &cm_t1_c3, &sec_t1_c3);

        let (mut root_t0, sub_t0) = build_valid_bucket0_subtree_and_root(
            &info,
            &sks,
            0,
            12,
            1_750_000_200,
            &[(0, cm_t0_c2)],
        );
        root_t0.state = TreeState::Retired;
        info.trees.active_tree_id = 1;
        info.trees.retired_trees = vec![RetiredTreeInfo {
            tree_id: 0,
            final_root: root_t0.anchor_root,
            leaf_count: root_t0.leaf_count,
            retired_at_epoch: 10,
            sunset_unix: 1_900_000_000,
        }];
        let (root_t1, sub_t1) = build_valid_bucket0_subtree_and_root(
            &info,
            &sks,
            1,
            12,
            1_750_000_200,
            &[(0, cm_t1_c0), (1, cm_t1_c3)],
        );

        let h0 = encrypt_recovery_hint(&sec_t0_c2, 11_000, &BEARER_LOCK_HASH).unwrap();
        let h1 = encrypt_recovery_hint(&sec_t1_c0, 22_000, &BEARER_LOCK_HASH).unwrap();
        let h2 = encrypt_recovery_hint(&sec_t1_c3, 33_000, &BEARER_LOCK_HASH).unwrap();
        let hints = vec![
            RestoreHintEntry { tag: h0.tag, tree_id: 0, leaf_index: 0, ciphertext: h0.ciphertext },
            RestoreHintEntry { tag: h1.tag, tree_id: 1, leaf_index: 0, ciphertext: h1.ciphertext },
            RestoreHintEntry { tag: h2.tag, tree_id: 1, leaf_index: 1, ciphertext: h2.ciphertext },
        ];

        struct Scr06RestoreTransport {
            info: FederationInfo,
            root_t0: MerkleRootResponse,
            sub_t0: MerkleSubtreeResponse,
            root_t1: MerkleRootResponse,
            sub_t1: MerkleSubtreeResponse,
            hints: Vec<RestoreHintEntry>,
            split_nf: Hash32,
            spent_nf: Hash32,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for Scr06RestoreTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/info") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.info).unwrap(),
                    });
                }
                if url.ends_with("/v1/merkle/root/0") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.root_t0).unwrap(),
                    });
                }
                if url.ends_with("/v1/merkle/root/1") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.root_t1).unwrap(),
                    });
                }
                if url.ends_with("/v1/merkle/subtree/0/0") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.sub_t0).unwrap(),
                    });
                }
                if url.ends_with("/v1/merkle/subtree/1/0") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.sub_t1).unwrap(),
                    });
                }
                Ok(HttpResponse { status: 404, body: vec![] })
            }
            async fn post_json(&self, url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/restore") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&RestoreResponse {
                            hints: self.hints.clone(),
                        })
                        .unwrap(),
                    });
                }
                if url.ends_with("/v1/checkstate") {
                    let req: CheckStateRequest = serde_json::from_str(body_json).unwrap();
                    // Split vote on `split_nf`: g0 & g1 say Unspent, g2 & g3 say Spent (2 vs 2 < M=3)!
                    let is_upper_guardian = url.starts_with("https://g2.") || url.starts_with("https://g3.");
                    let states: Vec<NullifierState> = req
                        .nullifiers
                        .iter()
                        .map(|nf| {
                            if *nf == self.spent_nf {
                                NullifierState::Spent
                            } else if *nf == self.split_nf {
                                if is_upper_guardian {
                                    NullifierState::Spent
                                } else {
                                    NullifierState::Unspent
                                }
                            } else {
                                NullifierState::Unspent
                            }
                        })
                        .collect();
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&CheckStateResponse {
                            tree_id: req.tree_id,
                            states,
                            preimages: Vec::new(),
                        })
                        .unwrap(),
                    });
                }
                Ok(HttpResponse { status: 404, body: vec![] })
            }
        }

        let transport = Arc::new(Scr06RestoreTransport {
            info: info.clone(),
            root_t0,
            sub_t0,
            root_t1,
            sub_t1,
            hints,
            split_nf: nf_t1_c0,
            spent_nf: nf_t1_c3,
        });
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_scr06".into(),
            Arc::clone(&transport),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_300)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );

        // 1. `restore_federation` MUST NOT abort on the 2-vs-2 split-vote nullifier (`nf_t1_c0`)!
        let summary = engine.restore_federation(&fed_id, 8).await.unwrap();
        assert_eq!(summary.unspent_notes_restored, 2);
        // 2. Cumulative sum across rotated trees:
        //    Tree 0 max=2 -> next = 2 + 1 + 16 = 19; Tree 1 max=3 -> next = 3 + 1 + 16 = 20.
        //    Cumulative sum = 19 + 20 = 39 (strictly > max 20!).
        let expected_t0 = 2 + 1 + MonotonicCounterTracker::RESTORE_SAFETY_MARGIN;
        let expected_t1 = 3 + 1 + MonotonicCounterTracker::RESTORE_SAFETY_MARGIN;
        assert_eq!(
            engine.state.mint_claim_counters.get(&hex::encode(fed_id)).copied(),
            Some(expected_t0 + expected_t1),
            "mint_claim_counters must advance to cumulative sum across rotated trees"
        );

        // 3. `reconcile_hd_output_via_restore` MUST run `checkstate`, distinguish
        //    `AlreadySpent` from `NotFound`, and refuse to insert already-spent note `cm_t1_c3`!
        let notes_before = engine.state.notes.len();
        let rec_spent = engine
            .reconcile_hd_output_via_restore(&fed_id, 1, 3, 33_000, &sec_t1_c3, &cm_t1_c3)
            .await
            .unwrap();
        assert!(
            matches!(rec_spent, crate::ecash::restore::HdRestoreOutcome::AlreadySpent),
            "spent note must classify as AlreadySpent and never be re-inserted as spendable, got: {rec_spent:?}"
        );
        assert_eq!(engine.state.notes.len(), notes_before);
    }

    #[tokio::test]
    async fn scr07_mint_counter_persisted_pre_request_backoff_and_deep_ext_claim_resolution() {
        use scruple_cash_core::{
            compute_mint_quote_attestation_digest_for, format_address_bech32m, MintQuote,
            MintQuoteRequest, MintQuoteState, ADDR_VERSION_MULTISIG_SQISIGN_L1,
        };

        let (info, sks) = make_test_3of4_with_keys(10);
        let fed_id = info.federation_id;
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();
        let storage = Arc::new(MemStorage::default());

        struct Scr07Transport {
            info: FederationInfo,
            sks: Vec<ml_dsa_65::PrivateKey>,
            storage: Arc<MemStorage>,
            saved_before_post: Mutex<bool>,
            poll_count: Mutex<usize>,
            sleeps_ms: Mutex<Vec<u64>>,
            last_quote: Mutex<Option<MintQuote>>,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for Scr07Transport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.contains("/v1/mint/quote/xsl/") {
                    let mut c = self.poll_count.lock().unwrap();
                    *c += 1;
                    // First fanout (4 guardian calls) simulates gossip lag (only 1 agrees -> 404 on rest).
                    if *c <= 4 && !url.starts_with("https://g0.") {
                        return Ok(HttpResponse {
                            status: 404,
                            body: br#"{"code":3001,"detail":"not yet gossiped"}"#.to_vec(),
                        });
                    }
                    let q = self.last_quote.lock().unwrap().clone().unwrap();
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&q).unwrap(),
                    });
                }
                Ok(HttpResponse { status: 404, body: vec![] })
            }
            async fn post_json(&self, url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/mint/quote/xsl") {
                    // Assert encrypted vault was already persisted with incremented mint_claim_counters
                    // BEFORE this HTTP request was sent!
                    *self.saved_before_post.lock().unwrap() = !self.storage.0.lock().unwrap().is_empty();
                    let req: MintQuoteRequest = serde_json::from_str(body_json).unwrap();
                    let addr = format_address_bech32m(
                        Network::Mainnet,
                        ADDR_VERSION_MULTISIG_SQISIGN_L1,
                        &[0x55u8; 32],
                    );
                    let qid = "mq_scr07_1".to_string();
                    let digest = compute_mint_quote_attestation_digest_for(
                        &self.info.federation_id,
                        &qid,
                        &addr,
                        req.amount_grains,
                        1_750_003_600,
                        Some(&req.claim_pubkey),
                    );
                    let sigs = sign_digest_quorum(&digest, &self.sks, 3);
                    let quote = MintQuote {
                        quote_id: qid,
                        address: addr,
                        amount_grains: req.amount_grains,
                        credited_grains: 0,
                        confirmations: 0,
                        required_confirmations: 3,
                        state: MintQuoteState::Unpaid,
                        expiry_unix: 1_750_003_600,
                        monitor_until_unix: 1_750_086_400,
                        l1_txid: None,
                        claim_pubkey: Some(req.claim_pubkey),
                        guardian_sigs: sigs,
                        additional_quote_ids: vec![],
                    };
                    *self.last_quote.lock().unwrap() = Some(quote.clone());
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&quote).unwrap(),
                    });
                }
                Ok(HttpResponse { status: 404, body: vec![] })
            }
            async fn sleep_ms(&self, ms: u64) {
                self.sleeps_ms.lock().unwrap().push(ms);
            }
        }

        let transport = Arc::new(Scr07Transport {
            info: info.clone(),
            sks,
            storage: Arc::clone(&storage),
            saved_before_post: Mutex::new(false),
            poll_count: Mutex::new(0),
            sleeps_ms: Mutex::new(Vec::new()),
            last_quote: Mutex::new(None),
        });
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_scr07".into(),
            Arc::clone(&transport),
            Arc::clone(&storage),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );

        let q = engine.request_mint_quote(&fed_id, 50_000).await.unwrap();
        assert_eq!(q.quote_id, "mq_scr07_1");
        assert!(
            *transport.saved_before_post.lock().unwrap(),
            "mint_claim_counters must be persisted BEFORE POST /v1/mint/quote/xsl"
        );
        assert_eq!(
            *transport.sleeps_ms.lock().unwrap(),
            vec![100],
            "mint quote cross-check must back off with bounded delay on initial BFT gossip lag"
        );

        // Supplemental `_ext_` quote resolves via parent quote's cached `claim_key_index`.
        let (pk0, _) = derive_mint_claim_keypair(&engine.master_seed, &fed_id, 0);
        let (resolved_ext_idx, _) = engine
            .resolve_mint_claim_secret(&fed_id, "mq_scr07_1_ext_1", &pk0, None)
            .unwrap();
        assert_eq!(resolved_ext_idx, 0);

        // Older quote at index 3 when `current = 90` (deeper than `current - 64 = 26`) MUST resolve!
        engine
            .state
            .mint_claim_counters
            .insert(hex::encode(fed_id), 90);
        let (pk3, _) = derive_mint_claim_keypair(&engine.master_seed, &fed_id, 3);
        let (resolved_deep_idx, _) = engine
            .resolve_mint_claim_secret(&fed_id, "mq_older_quote", &pk3, None)
            .unwrap();
        assert_eq!(resolved_deep_idx, 3);
    }

    #[tokio::test]
    async fn scr_sip02_sip0003_subseed_isolation_token_roundtrip_and_legacy_recovery() {
        use scruple_cash_core::{
            derive_note_secret, encrypt_recovery_hint, RestoreHintEntry, RestoreResponse,
        };

        let parsed = parse_mnemonic_24(GOLDEN_24W).unwrap();
        let root_seed = mnemonic_to_master_seed(&parsed, "");

        // 1. Slot 0 is hard-rejected; slots 1 and 2 produce distinct 105-char `xslsubA...` tokens.
        assert!(derive_sip0003_sub_seed(&root_seed, 0).is_err());
        let sub1 = derive_sip0003_sub_seed(&root_seed, 1).unwrap();
        let sub2 = derive_sip0003_sub_seed(&root_seed, 2).unwrap();
        assert_ne!(*sub1, *root_seed);
        assert_ne!(*sub2, *root_seed);
        assert_ne!(*sub1, *sub2);

        let tok1 = derive_sip0003_sub_seed_token(&root_seed, 1).unwrap();
        assert_eq!(tok1.len(), SUBSEED_TOKEN_LEN);
        assert!(tok1.starts_with(SUBSEED_TOKEN_PREFIX));
        let (dec_idx, dec_seed) = decode_sip0003_sub_seed_token(&tok1).unwrap();
        assert_eq!(dec_idx, 1);
        assert_eq!(*dec_seed, *sub1);

        // Tampered checksum MUST fail decode!
        let mut bad_tok = tok1.as_str().to_string();
        let last = bad_tok.pop().unwrap();
        bad_tok.push(if last == 'A' { 'B' } else { 'A' });
        assert!(decode_sip0003_sub_seed_token(&bad_tok).is_err());

        // 2. Primary, Slot 1 (from mnemonic), Slot 1 (from `xslsubA...` token), and Slot 2:
        let (info, sks) = make_test_3of4_with_keys(10);
        let fed_id = info.federation_id;
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();

        // Build one legacy root-seed note at (tree 1, counter 0) to prove backward-compatible sweep!
        let legacy_sec = derive_note_secret(&root_seed, &fed_id, 1, 0);
        let legacy_cm = compute_commitment(
            &fed_id,
            1,
            42_000,
            &BEARER_LOCK_HASH,
            &compute_note_id(&legacy_sec),
        )
        .unwrap();
        let legacy_hint = encrypt_recovery_hint(&legacy_sec, 42_000, &BEARER_LOCK_HASH).unwrap();
        let (root_t1, sub_t1) = build_valid_bucket0_subtree_and_root(
            &info,
            &sks,
            1,
            15,
            1_750_000_250,
            &[(0, legacy_cm)],
        );

        struct LegacySweepTransport {
            info: FederationInfo,
            root_t1: MerkleRootResponse,
            sub_t1: MerkleSubtreeResponse,
            hint: RestoreHintEntry,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for LegacySweepTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/info") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.info).unwrap(),
                    });
                }
                if url.ends_with("/v1/merkle/root/1") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.root_t1).unwrap(),
                    });
                }
                if url.ends_with("/v1/merkle/subtree/1/0") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.sub_t1).unwrap(),
                    });
                }
                Ok(HttpResponse { status: 404, body: vec![] })
            }
            async fn post_json(&self, url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/restore") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&RestoreResponse {
                            hints: vec![self.hint.clone()],
                        })
                        .unwrap(),
                    });
                }
                if url.ends_with("/v1/checkstate") {
                    let req: CheckStateRequest = serde_json::from_str(body_json).unwrap();
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&CheckStateResponse {
                            tree_id: req.tree_id,
                            states: vec![NullifierState::Unspent; req.nullifiers.len()],
                            preimages: Vec::new(),
                        })
                        .unwrap(),
                    });
                }
                Ok(HttpResponse { status: 404, body: vec![] })
            }
        }

        let transport = Arc::new(LegacySweepTransport {
            info: info.clone(),
            root_t1,
            sub_t1,
            hint: RestoreHintEntry {
                tag: legacy_hint.tag,
                tree_id: 1,
                leaf_index: 0,
                ciphertext: legacy_hint.ciphertext,
            },
        });

        let mut primary = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "sip0003_primary".into(),
            Arc::clone(&transport),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        assert!(!primary.is_sub_seed());
        assert_eq!(primary.subseed_index(), None);

        // Primary allocates sequential sub-seed slot 1, then enforces restore confirmation gate.
        let (slot_idx, allocated_tok1) = primary.allocate_next_sub_seed_token().await.unwrap();
        assert_eq!(slot_idx, 1);
        assert_eq!(*allocated_tok1, *tok1);
        primary.mark_subseed_index_needs_confirmation().await.unwrap();
        assert!(primary.allocate_next_sub_seed_token().await.is_err());
        primary.confirm_next_subseed_index(5).await.unwrap();
        let (slot_5, _) = primary.allocate_next_sub_seed_token().await.unwrap();
        assert_eq!(slot_5, 5);

        let mut dev1_from_tok = ScrupleEcashEngine::open_from_sub_seed_token(
            &tok1,
            Network::Mainnet,
            "sip0003_dev1_tok".into(),
            Arc::clone(&transport),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        let dev1_from_mnemonic = ScrupleEcashEngine::open_from_mnemonic_with_subseed(
            GOLDEN_24W,
            Some(1),
            Network::Mainnet,
            "sip0003_dev1_m".into(),
            Arc::clone(&transport),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        let dev2 = ScrupleEcashEngine::open_from_mnemonic_with_subseed(
            GOLDEN_24W,
            Some(2),
            Network::Mainnet,
            "sip0003_dev2".into(),
            Arc::clone(&transport),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();

        // Sub-seed wallet refuses nested derivation and matches mnemonic-derived slot 1 bit-for-bit!
        assert!(dev1_from_tok.is_sub_seed());
        assert_eq!(dev1_from_tok.subseed_index(), Some(1));
        assert!(dev1_from_tok.derive_sub_seed_token(2).is_err());
        assert_eq!(
            dev1_from_tok.user_lock_pubkey_hex(),
            dev1_from_mnemonic.user_lock_pubkey_hex()
        );
        // Primary, Device 1, and Device 2 derive completely disjoint note secrets & lock keys!
        assert_ne!(primary.user_lock_pubkey_hex(), dev1_from_tok.user_lock_pubkey_hex());
        assert_ne!(dev1_from_tok.user_lock_pubkey_hex(), dev2.user_lock_pubkey_hex());
        assert_ne!(
            *derive_note_secret(&primary.master_seed, &fed_id, 1, 0),
            *derive_note_secret(&dev1_from_tok.master_seed, &fed_id, 1, 0)
        );
        assert_ne!(
            *derive_note_secret(&dev1_from_tok.master_seed, &fed_id, 1, 0),
            *derive_note_secret(&dev2.master_seed, &fed_id, 1, 0)
        );

        // Legacy root-seed recovery sweeps unspent legacy notes into a sub-seed wallet WITHOUT
        // polluting the sub-seed's local monotonic HD counters!
        dev1_from_tok.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );
        let sweep = dev1_from_tok
            .restore_legacy_root_seed(&fed_id, GOLDEN_24W, 8)
            .await
            .unwrap();
        assert_eq!(sweep.unspent_notes_restored, 1);
        assert_eq!(sweep.restored_balance_grains, 42_000);
        assert_eq!(dev1_from_tok.state.counters.peek(&fed_id, 1), 0);
        assert_eq!(dev1_from_tok.state.notes[0].hd_counter, None);
    }

    #[tokio::test]
    async fn c1_send_rejects_oversized_memo_before_counter_or_swap() {
        let (info, _sks) = make_test_3of4_with_keys(10);
        let fed_id = info.federation_id;
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();
        let get_calls = Arc::new(AtomicUsize::new(0));
        let post_calls = Arc::new(AtomicUsize::new(0));

        struct CountingTransport {
            get_calls: Arc<AtomicUsize>,
            post_calls: Arc<AtomicUsize>,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for CountingTransport {
            async fn get(&self, _url: &str) -> Result<HttpResponse, TransportError> {
                self.get_calls.fetch_add(1, Ordering::SeqCst);
                Ok(HttpResponse {
                    status: 500,
                    body: Vec::new(),
                })
            }
            async fn post_json(
                &self,
                _url: &str,
                _body_json: &str,
            ) -> Result<HttpResponse, TransportError> {
                self.post_calls.fetch_add(1, Ordering::SeqCst);
                Ok(HttpResponse {
                    status: 500,
                    body: Vec::new(),
                })
            }
        }

        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_c1_precheck".into(),
            Arc::new(CountingTransport {
                get_calls: Arc::clone(&get_calls),
                post_calls: Arc::clone(&post_calls),
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info,
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );
        engine.state.notes = vec![dummy_note(fed_id, 1, 0, 50_000)];

        // 257-byte ASCII memo rejected BEFORE counter allocation, WAL write, or network calls.
        let ascii_257 = "a".repeat(scruple_cash_core::MAX_MEMO_LEN + 1);
        let err = engine
            .send_bearer(&fed_id, 10_000, &ascii_257)
            .await
            .unwrap_err();
        assert!(matches!(err, ScrupleError::InvalidArgument(_)));
        assert_eq!(engine.state.counters.peek(&fed_id, 1), 0);
        assert_eq!(engine.state.send_counters.peek(&fed_id, 1), 0);
        assert!(engine.state.pending_sends.is_empty());
        assert!(matches!(engine.state.notes[0].state, EcashNoteState::Unspent));
        assert_eq!(get_calls.load(Ordering::SeqCst), 0);
        assert_eq!(post_calls.load(Ordering::SeqCst), 0);

        // Multi-byte UTF-8 memo (65 * 4 = 260 bytes > 256) rejected on send_p2pk too.
        let utf8_260 = "🦀".repeat(65);
        assert_eq!(utf8_260.len(), 260);
        let err_p2pk = engine
            .send_p2pk(&fed_id, 10_000, [0x77u8; PK_LEN], 0, None, &utf8_260)
            .await
            .unwrap_err();
        assert!(matches!(err_p2pk, ScrupleError::InvalidArgument(_)));
        assert_eq!(engine.state.counters.peek(&fed_id, 1), 0);
        assert_eq!(engine.state.send_counters.peek(&fed_id, 1), 0);
        assert!(engine.state.pending_sends.is_empty());
        assert_eq!(get_calls.load(Ordering::SeqCst), 0);
        assert_eq!(post_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn c1_resume_legacy_pending_send_with_oversized_memo_recovers_cleanly() {
        use crate::ecash::state::PendingSendRecord;
        use scruple_cash_core::{compute_swap_bind_digest, SwapRequest, MAX_MEMO_LEN};

        let (info, sks) = make_test_3of4_with_keys(10);
        let fed_id = info.federation_id;
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();

        // Probe engine to derive exact HD change commitment for counter 0 on tree 1.
        let probe = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_c1_resume_probe".into(),
            Arc::new(BftMockTransport {
                honest_info: info.clone(),
                lying_info: info.clone(),
                lying_url_prefix: "https://none.invalid".into(),
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_200)),
        )
        .await
        .unwrap();

        let mut in_note = dummy_note(fed_id, 1, 0, 50_000);
        let in_cm = compute_commitment(
            &fed_id,
            1,
            in_note.amount,
            &BEARER_LOCK_HASH,
            &compute_note_id(&in_note.secret),
        )
        .unwrap();
        let in_nf = in_note.nullifier().unwrap();

        let change_amount = 39_990u64;
        let recip_amount = 10_000u64;
        let change_derived = probe.derive_hd_output(&fed_id, 1, 0, change_amount).unwrap();
        let recip_secret = [0x22u8; 32];
        let recip_cm = compute_commitment(
            &fed_id,
            1,
            recip_amount,
            &BEARER_LOCK_HASH,
            &compute_note_id(&recip_secret),
        )
        .unwrap();

        // Leaf 0 = input note, Leaf 1 = change output, Leaf 2 = recipient output.
        let (root, sub) = build_valid_bucket0_subtree_and_root(
            &info,
            &sks,
            1,
            20,
            1_750_000_200,
            &[(0, in_cm), (1, change_derived.commitment), (2, recip_cm)],
        );

        struct SwapResumeTransport {
            info: FederationInfo,
            root: MerkleRootResponse,
            sub: MerkleSubtreeResponse,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for SwapResumeTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/info") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.info).unwrap(),
                    });
                }
                if url.ends_with("/v1/merkle/root/1") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.root).unwrap(),
                    });
                }
                if url.ends_with("/v1/merkle/subtree/1/0") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.sub).unwrap(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    body: Vec::new(),
                })
            }
            async fn post_json(
                &self,
                url: &str,
                body_json: &str,
            ) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/restore") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&scruple_cash_core::RestoreResponse {
                            hints: Vec::new(),
                        })
                        .unwrap(),
                    });
                }
                if url.ends_with("/v1/swap") {
                    let req: SwapRequest = serde_json::from_str(body_json).unwrap();
                    let resp = SwapResponse {
                        request_id: req.request_id,
                        out_tree_id: req.out_tree_id,
                        leaf_indices: vec![1, 2],
                        new_root: self.root.anchor_root,
                        epoch_id: self.root.epoch_id,
                        epoch_timestamp: self.root.epoch_timestamp,
                        guardian_sigs: self.root.guardian_sigs.clone(),
                    };
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&resp).unwrap(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    body: Vec::new(),
                })
            }
        }

        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_c1_resume".into(),
            Arc::new(SwapResumeTransport {
                info: info.clone(),
                root,
                sub,
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_200)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: info.clone(),
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );

        let req_id = "legacy_oversized_memo_send".to_string();
        in_note.state = EcashNoteState::PendingSend {
            request_id: req_id.clone(),
        };
        engine.state.notes = vec![in_note.clone()];

        let legacy_memo = format!("prefix-{}", "🦀".repeat(75)); // 7 + 300 = 307 UTF-8 bytes
        let legacy_gw = format!("https://g0.mint.example/{}", "x".repeat(260));
        let bind_digest = compute_swap_bind_digest(&req_id, &[]);
        engine.state.pending_sends.insert(
            req_id.clone(),
            PendingSendRecord {
                request_id: req_id.clone(),
                fed_id,
                suite_id: info.suite_id,
                gateway_url: legacy_gw,
                in_tree_id: 1,
                out_tree_id: 1,
                input_note_ids: vec![in_note.id.clone()],
                input_nullifiers: vec![in_nf],
                change_counter: Some(0),
                change_amount,
                send_counter: Some(0),
                recipient_secret: recip_secret,
                recipient_amount: recip_amount,
                recipient_lock_desc: None,
                out_commitments: vec![change_derived.commitment, recip_cm],
                bind_digest,
                recovery_hints: Vec::new(),
                fee_grains: 10,
                memo: legacy_memo.clone(),
                is_migration: false,
                is_consolidation: false,
                tx_kind: EcashTxKind::SendBearer,
            },
        );

        let res = engine.resume_pending_send(&req_id).await.unwrap();
        assert_eq!(res.amount_grains, recip_amount);
        assert_eq!(res.change_grains, change_amount);
        assert!(engine.state.pending_sends.is_empty());
        assert_eq!(engine.state.outgoing_tokens.len(), 1);
        assert_eq!(engine.state.outgoing_tokens[0].memo, legacy_memo);

        let decoded = TokenV1::decode_string(&res.token).unwrap();
        assert!(decoded.memo.len() <= MAX_MEMO_LEN);
        assert!(decoded.memo.starts_with("prefix-"));
        assert!(decoded.gateway_url.is_empty());
        assert!(matches!(engine.state.notes[0].state, EcashNoteState::Spent));
        assert!(engine
            .state
            .notes
            .iter()
            .any(|n| n.amount == change_amount && matches!(n.state, EcashNoteState::Unspent)));
    }

    #[tokio::test]
    async fn h2_rolling_upgrade_post_quorum_capability_voting_never_splits_or_spoofs() {
        use scruple_cash_core::{LOCK_TAG_HTLC, LOCK_TAG_HTLC_SHA256, LOCK_TAG_P2PK};

        let legacy = make_test_3of4_fed_info(100);
        let urls: Vec<String> = legacy
            .custody
            .guardians
            .iter()
            .map(|g| g.url.clone())
            .collect();

        let mut upgraded = legacy.clone();
        upgraded.supported_lock_tags = vec![LOCK_TAG_P2PK, LOCK_TAG_HTLC, LOCK_TAG_HTLC_SHA256];
        upgraded.htlc_preimage_disclosure = true;

        let mut byzantine = legacy.clone();
        byzantine.supported_lock_tags =
            vec![LOCK_TAG_P2PK, LOCK_TAG_HTLC, LOCK_TAG_HTLC_SHA256, 0x99];
        byzantine.htlc_preimage_disclosure = true;

        struct PerGuardianInfoTransport {
            by_prefix: Vec<(String, FederationInfo)>,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for PerGuardianInfoTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                for (prefix, info) in &self.by_prefix {
                    if url.starts_with(prefix) {
                        return Ok(HttpResponse {
                            status: 200,
                            body: serde_json::to_vec(info).unwrap(),
                        });
                    }
                }
                Ok(HttpResponse {
                    status: 503,
                    body: Vec::new(),
                })
            }
            async fn post_json(&self, _u: &str, _b: &str) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse {
                    status: 404,
                    body: Vec::new(),
                })
            }
        }

        // Case 1: 2 legacy + 2 upgraded during rolling upgrade -> quorum succeeds without splitting,
        // `0x03` and `htlc_preimage_disclosure` stay disabled until >= M (3) guardians advertise them.
        let engine_half = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "h2_half".into(),
            Arc::new(PerGuardianInfoTransport {
                by_prefix: vec![
                    (urls[0].clone(), legacy.clone()),
                    (urls[1].clone(), legacy.clone()),
                    (urls[2].clone(), upgraded.clone()),
                    (urls[3].clone(), upgraded.clone()),
                ],
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        let half_agreed = engine_half
            .fetch_quorum_federation_info(&urls, None, Some(&legacy.federation_id))
            .await
            .unwrap();
        assert_eq!(
            half_agreed.supported_lock_tags,
            vec![LOCK_TAG_P2PK, LOCK_TAG_HTLC]
        );
        assert!(!half_agreed.supports_lock_tag(LOCK_TAG_HTLC_SHA256));
        assert!(!half_agreed.htlc_preimage_disclosure);

        // Case 2: 1 Byzantine spoofing `0x03`, `0x99`, and `htlc_preimage_disclosure = true` vs
        // 3 legacy honest guardians -> spoofing rejected.
        let engine_byz = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "h2_byz".into(),
            Arc::new(PerGuardianInfoTransport {
                by_prefix: vec![
                    (urls[0].clone(), byzantine),
                    (urls[1].clone(), legacy.clone()),
                    (urls[2].clone(), legacy.clone()),
                    (urls[3].clone(), legacy.clone()),
                ],
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        let byz_agreed = engine_byz
            .fetch_quorum_federation_info(&urls, None, Some(&legacy.federation_id))
            .await
            .unwrap();
        assert_eq!(
            byz_agreed.supported_lock_tags,
            vec![LOCK_TAG_P2PK, LOCK_TAG_HTLC]
        );
        assert!(!byz_agreed.htlc_preimage_disclosure);

        // Case 3: 3 upgraded + 1 legacy (>= M threshold) -> `0x03` and `htlc_preimage_disclosure`
        // become active.
        let engine_quorum = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "h2_quorum".into(),
            Arc::new(PerGuardianInfoTransport {
                by_prefix: vec![
                    (urls[0].clone(), upgraded.clone()),
                    (urls[1].clone(), upgraded.clone()),
                    (urls[2].clone(), upgraded),
                    (urls[3].clone(), legacy.clone()),
                ],
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        let quorum_agreed = engine_quorum
            .fetch_quorum_federation_info(&urls, None, Some(&legacy.federation_id))
            .await
            .unwrap();
        assert_eq!(
            quorum_agreed.supported_lock_tags,
            vec![LOCK_TAG_P2PK, LOCK_TAG_HTLC, LOCK_TAG_HTLC_SHA256]
        );
        assert!(quorum_agreed.supports_lock_tag(LOCK_TAG_HTLC_SHA256));
        assert!(quorum_agreed.htlc_preimage_disclosure);
    }

    #[tokio::test]
    async fn h3_m7_quorum_source_binding_duplicate_url_and_single_url_guards() {
        let (honest, sks) = make_test_3of4_with_keys(100);
        let fed_id = honest.federation_id;
        let urls: Vec<String> = honest
            .custody
            .guardians
            .iter()
            .map(|g| g.url.clone())
            .collect();

        struct StaticInfoTransport {
            info: FederationInfo,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for StaticInfoTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/info") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.info).unwrap(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    body: Vec::new(),
                })
            }
            async fn post_json(&self, _u: &str, _b: &str) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse {
                    status: 404,
                    body: Vec::new(),
                })
            }
        }

        let engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "h3_m7".into(),
            Arc::new(StaticInfoTransport {
                info: honest.clone(),
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();

        // 1. Single URL for N=4 federation MUST be rejected (cannot bypass quorum!).
        let err_single = engine
            .fetch_quorum_federation_info(&[urls[0].clone()], None, Some(&fed_id))
            .await
            .unwrap_err();
        assert!(matches!(err_single, ScrupleError::InvalidAttestation(_)));

        // 2. Aliased duplicates of g0 collapse to 1 canonical URL and MUST be rejected.
        let aliased_g0 = vec![
            "https://g0.mint.example".to_string(),
            "https://G0.MINT.EXAMPLE/".to_string(),
            "https://g0.mint.example:443/".to_string(),
        ];
        assert!(engine
            .fetch_quorum_federation_info(&aliased_g0, None, Some(&fed_id))
            .await
            .is_err());

        // 3. 2 honest guardians + 2 aliases of g0 only yield 2 distinct votes (< threshold 3).
        let inflated_2 = vec![
            urls[0].clone(),
            "https://G0.MINT.EXAMPLE:443".to_string(),
            urls[1].clone(),
            "https://g1.mint.example/".to_string(),
        ];
        assert!(engine
            .fetch_quorum_federation_info(&inflated_2, None, Some(&fed_id))
            .await
            .is_err());

        // 4. Rogue proxy URL not in `info.custody.guardians` cannot contribute a vote!
        let with_rogue = vec![
            urls[0].clone(),
            urls[1].clone(),
            "https://rogue.attacker.example".to_string(),
        ];
        assert!(engine
            .fetch_quorum_federation_info(&with_rogue, None, Some(&fed_id))
            .await
            .is_err());

        // 5. Duplicate canonical guardian URLs inside `/v1/info` MUST be rejected!
        let mut dup_info = honest.clone();
        dup_info.custody.guardians[1].url = "https://G0.MINT.EXAMPLE:443/".to_string();
        let dup_engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "h3_dup".into(),
            Arc::new(StaticInfoTransport { info: dup_info }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        assert!(dup_engine
            .fetch_quorum_federation_info(&urls, None, Some(&fed_id))
            .await
            .is_err());

        // 6. Both `sync_federation` and `sync_federation_and_notes` propagate `resolve_guardian_urls`
        //    errors instead of silently swallowing them (5 stored URLs > guardians_total 4 when
        //    info advertises empty descriptor URLs).
        let mut empty_url_info = honest.clone();
        for g in &mut empty_url_info.custody.guardians {
            g.url.clear();
        }
        let (root, _) = build_valid_bucket0_subtree_and_root(
            &empty_url_info,
            &sks,
            1,
            11,
            1_750_000_100,
            &[],
        );
        struct SyncResolveErrTransport {
            info: FederationInfo,
            root: MerkleRootResponse,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for SyncResolveErrTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/info") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.info).unwrap(),
                    });
                }
                if url.ends_with("/v1/merkle/root/1") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.root).unwrap(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    body: Vec::new(),
                })
            }
            async fn post_json(&self, _u: &str, _b: &str) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse {
                    status: 404,
                    body: Vec::new(),
                })
            }
        }
        let mut sync_engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "h3_sync_err".into(),
            Arc::new(SyncResolveErrTransport {
                info: empty_url_info.clone(),
                root,
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_100)),
        )
        .await
        .unwrap();
        let mut five_urls = urls.clone();
        five_urls.push("https://g4.extra.example".to_string());
        sync_engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info: empty_url_info,
                guardian_urls: five_urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );
        let err_sync = sync_engine.sync_federation(&fed_id).await.unwrap_err();
        assert!(
            matches!(err_sync, ScrupleError::InvalidFederation(_)),
            "sync_federation must propagate resolve_guardian_urls error, got {err_sync}"
        );
        let err_sync_all = sync_engine
            .sync_federation_and_notes(&fed_id)
            .await
            .unwrap_err();
        assert!(
            matches!(err_sync_all, ScrupleError::InvalidFederation(_)),
            "sync_federation_and_notes must propagate resolve_guardian_urls error, got {err_sync_all}"
        );
    }

    #[tokio::test]
    async fn m2_reclaim_outgoing_requires_quorum_checkstate_before_marking_claimed() {
        let (info, sks) = make_test_3of4_with_keys(10);
        let fed_id = info.federation_id;
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();

        let out_secret = [0x66u8; 32];
        let out_cm = compute_commitment(
            &fed_id,
            1,
            25_000,
            &BEARER_LOCK_HASH,
            &compute_note_id(&out_secret),
        )
        .unwrap();
        let out_nf = compute_nullifier(&fed_id, 1, &out_cm, &out_secret);
        let (root, sub) =
            build_valid_bucket0_subtree_and_root(&info, &sks, 1, 12, 1_750_000_100, &[(0, out_cm)]);

        let out_tok = TokenV1 {
            version: TOKEN_VERSION_V1,
            suite_id: SUITE_PQ_STARK_BLAKE3,
            fed_id,
            gateway_url: urls[0].clone(),
            memo: "reclaim-test".into(),
            notes: vec![CompactNote {
                tree_id: 1,
                leaf_index: 0,
                amount: 25_000,
                secret: out_secret,
                lock_desc: None,
            }],
        }
        .encode_string()
        .unwrap();

        #[derive(Clone, Copy)]
        enum CheckstateMode {
            SingleRogueSpent, // 1 Spent + 3 Unspent -> quorum says Unspent
            SplitTwoTwo,      // 2 Spent + 2 Unspent -> no quorum
            QuorumSpent,      // 3 Spent + 1 Unspent -> quorum says Spent
        }

        struct ReclaimQuorumTransport {
            info: FederationInfo,
            root: MerkleRootResponse,
            sub: MerkleSubtreeResponse,
            mode: Mutex<CheckstateMode>,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for ReclaimQuorumTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/info") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.info).unwrap(),
                    });
                }
                if url.ends_with("/v1/merkle/root/1") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.root).unwrap(),
                    });
                }
                if url.ends_with("/v1/merkle/subtree/1/0") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.sub).unwrap(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    body: Vec::new(),
                })
            }
            async fn post_json(
                &self,
                url: &str,
                body_json: &str,
            ) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/restore") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&scruple_cash_core::RestoreResponse {
                            hints: Vec::new(),
                        })
                        .unwrap(),
                    });
                }
                if url.ends_with("/v1/swap") {
                    // Single rogue guardian returns HTTP 409 / code 4002.
                    return Ok(HttpResponse {
                        status: 409,
                        body: br#"{"code":4002,"detail":"nullifier already spent"}"#.to_vec(),
                    });
                }
                if url.ends_with("/v1/checkstate") {
                    let req: CheckStateRequest = serde_json::from_str(body_json).unwrap();
                    let mode = *self.mode.lock().unwrap();
                    let is_g0 = url.starts_with("https://g0.");
                    let is_g1 = url.starts_with("https://g1.");
                    let is_g2 = url.starts_with("https://g2.");
                    let st = match mode {
                        CheckstateMode::SingleRogueSpent => {
                            if is_g0 {
                                NullifierState::Spent
                            } else {
                                NullifierState::Unspent
                            }
                        }
                        CheckstateMode::SplitTwoTwo => {
                            if is_g0 || is_g1 {
                                NullifierState::Spent
                            } else {
                                NullifierState::Unspent
                            }
                        }
                        CheckstateMode::QuorumSpent => {
                            if is_g0 || is_g1 || is_g2 {
                                NullifierState::Spent
                            } else {
                                NullifierState::Unspent
                            }
                        }
                    };
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&CheckStateResponse {
                            tree_id: req.tree_id,
                            states: vec![st; req.nullifiers.len()],
                            preimages: Vec::new(),
                        })
                        .unwrap(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    body: Vec::new(),
                })
            }
        }

        let transport = Arc::new(ReclaimQuorumTransport {
            info: info.clone(),
            root,
            sub,
            mode: Mutex::new(CheckstateMode::SingleRogueSpent),
        });
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "m2_reclaim".into(),
            Arc::clone(&transport),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_100)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info,
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );
        engine.state.outgoing_tokens.push(OutgoingTokenRecord {
            id: "out_m2".into(),
            fed_id,
            amount_grains: 25_000,
            fee_grains: 10,
            memo: "reclaim-test".into(),
            token: out_tok,
            tree_id: 1,
            leaf_indices: vec![0],
            nullifiers_hex: vec![hex::encode(out_nf)],
            created_at: 1_750_000_050,
            status: OutgoingTokenStatus::Unclaimed,
            send_counter: Some(0),
            has_lock_descriptor: false,
        });

        // 1. Rogue 409/4002 while quorum says Unspent -> status MUST stay Unclaimed!
        let err1 = engine.reclaim_outgoing("out_m2").await.unwrap_err();
        assert!(matches!(err1, ScrupleError::Api { status: 409, .. }));
        assert_eq!(
            engine.state.outgoing_tokens[0].status,
            OutgoingTokenStatus::Unclaimed
        );

        // 2. Rogue 409/4002 with 2-vs-2 split (no quorum) -> status MUST stay Unclaimed!
        *transport.mode.lock().unwrap() = CheckstateMode::SplitTwoTwo;
        let err2 = engine.reclaim_outgoing("out_m2").await.unwrap_err();
        assert!(matches!(err2, ScrupleError::Api { status: 409, .. }));
        assert_eq!(
            engine.state.outgoing_tokens[0].status,
            OutgoingTokenStatus::Unclaimed
        );

        // 3. 409/4002 corroborated by 3-of-4 Spent quorum -> transitions to Claimed!
        *transport.mode.lock().unwrap() = CheckstateMode::QuorumSpent;
        let err3 = engine.reclaim_outgoing("out_m2").await.unwrap_err();
        assert!(
            err3.to_string().contains("already claimed"),
            "got: {err3}"
        );
        assert_eq!(
            engine.state.outgoing_tokens[0].status,
            OutgoingTokenStatus::Claimed
        );
    }

    #[tokio::test]
    async fn m3_mint_and_melt_limits_precheck_and_pre_melt_consolidation() {
        use scruple_cash_core::{
            format_address_bech32m, MeltQuote, MeltRequest, MeltResponse, SwapRequest,
            ADDR_VERSION_MULTISIG_SQISIGN_L1,
        };

        let (mut info, sks) = make_test_3of4_with_keys(10);
        info.limits.min_mint_grains = 10_000;
        info.limits.max_mint_grains = 500_000;
        info.limits.min_melt_grains = 10_000;
        info.limits.max_melt_grains = 500_000;
        let fed_id = info.federation_id;
        let urls: Vec<String> = info.custody.guardians.iter().map(|g| g.url.clone()).collect();
        let target_addr = format_address_bech32m(
            Network::Mainnet,
            ADDR_VERSION_MULTISIG_SQISIGN_L1,
            &[0x88u8; 32],
        );

        // 5 fragmented 10_000-grain notes (total 50_000, top-4 = 40_000 < 44_000 needed for 42_000 melt + 2_000 reserve).
        let mut init_notes = Vec::new();
        let mut init_leaves = Vec::new();
        for i in 0..5u32 {
            let n = dummy_note(fed_id, 1, i, 10_000);
            let cm = compute_commitment(
                &fed_id,
                1,
                n.amount,
                &BEARER_LOCK_HASH,
                &compute_note_id(&n.secret),
            )
            .unwrap();
            init_leaves.push((i, cm));
            init_notes.push(n);
        }
        let (init_root, init_sub) =
            build_valid_bucket0_subtree_and_root(&info, &sks, 1, 15, 1_750_000_100, &init_leaves);

        struct M3Transport {
            info: FederationInfo,
            sks: Vec<ml_dsa_65::PrivateKey>,
            target_addr: String,
            leaves: Mutex<Vec<(u32, Hash32)>>,
            root: Mutex<MerkleRootResponse>,
            sub: Mutex<MerkleSubtreeResponse>,
            post_log: Mutex<Vec<String>>,
            last_melt_quote: Mutex<Option<MeltQuote>>,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for M3Transport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/info") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.info).unwrap(),
                    });
                }
                if url.ends_with("/v1/merkle/root/1") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&*self.root.lock().unwrap()).unwrap(),
                    });
                }
                if url.ends_with("/v1/merkle/subtree/1/0") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&*self.sub.lock().unwrap()).unwrap(),
                    });
                }
                if url.contains("/v1/melt/quote/xsl/")
                    && let Some(q) = self.last_melt_quote.lock().unwrap().clone()
                {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&q).unwrap(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    body: Vec::new(),
                })
            }
            async fn post_json(
                &self,
                url: &str,
                body_json: &str,
            ) -> Result<HttpResponse, TransportError> {
                if let Some(path) = url.split(".mint.example").nth(1) {
                    self.post_log.lock().unwrap().push(path.to_string());
                }
                if url.ends_with("/v1/checkstate") {
                    let req: CheckStateRequest = serde_json::from_str(body_json).unwrap();
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&CheckStateResponse {
                            tree_id: req.tree_id,
                            states: vec![NullifierState::Unspent; req.nullifiers.len()],
                            preimages: Vec::new(),
                        })
                        .unwrap(),
                    });
                }
                if url.ends_with("/v1/swap") {
                    let req: SwapRequest = serde_json::from_str(body_json).unwrap();
                    let mut leaves = self.leaves.lock().unwrap();
                    let mut assigned = Vec::new();
                    for cm in &req.out_commitments {
                        let idx = leaves.len() as u32;
                        leaves.push((idx, *cm));
                        assigned.push(idx);
                    }
                    let next_ep = self.root.lock().unwrap().epoch_id + 1;
                    let (new_root, new_sub) = build_valid_bucket0_subtree_and_root(
                        &self.info,
                        &self.sks,
                        req.out_tree_id,
                        next_ep,
                        1_750_000_200,
                        &leaves,
                    );
                    let resp = SwapResponse {
                        request_id: req.request_id,
                        out_tree_id: req.out_tree_id,
                        leaf_indices: assigned,
                        new_root: new_root.anchor_root,
                        epoch_id: new_root.epoch_id,
                        epoch_timestamp: new_root.epoch_timestamp,
                        guardian_sigs: new_root.guardian_sigs.clone(),
                    };
                    *self.root.lock().unwrap() = new_root;
                    *self.sub.lock().unwrap() = new_sub;
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&resp).unwrap(),
                    });
                }
                if url.ends_with("/v1/melt/quote/xsl") {
                    let q = MeltQuote {
                        quote_id: "mq_m3_1".into(),
                        address: self.target_addr.clone(),
                        amount_grains: 42_000,
                        fee_reserve_grains: 2_000,
                        speed: MeltSpeed::Batched,
                        state: MeltState::Unpaid,
                        expiry_unix: 1_750_003_600,
                        l1_txid: None,
                        change_leaf_indices: vec![],
                        refund_leaf_index: None,
                        confirmations: 0,
                        required_confirmations: 3,
                        guardian_sigs: vec![],
                    };
                    *self.last_melt_quote.lock().unwrap() = Some(q.clone());
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&q).unwrap(),
                    });
                }
                if url.ends_with("/v1/melt/xsl") {
                    let req: MeltRequest = serde_json::from_str(body_json).unwrap();
                    let cur_root = self.root.lock().unwrap().clone();
                    let resp = MeltResponse {
                        request_id: req.request_id,
                        quote_id: req.quote_id,
                        state: MeltState::Pending,
                        l1_txid: None,
                        confirmations: 0,
                        required_confirmations: 3,
                        change_leaf_indices: vec![],
                        refund_leaf_index: None,
                        epoch_id: cur_root.epoch_id,
                        epoch_timestamp: cur_root.epoch_timestamp,
                        guardian_sigs: cur_root.guardian_sigs,
                    };
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&resp).unwrap(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    body: Vec::new(),
                })
            }
        }

        let transport = Arc::new(M3Transport {
            info: info.clone(),
            sks,
            target_addr: target_addr.clone(),
            leaves: Mutex::new(init_leaves),
            root: Mutex::new(init_root),
            sub: Mutex::new(init_sub),
            post_log: Mutex::new(Vec::new()),
            last_melt_quote: Mutex::new(None),
        });
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "m3_limits".into(),
            Arc::clone(&transport),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_100)),
        )
        .await
        .unwrap();
        engine.state.federations.insert(
            hex::encode(fed_id),
            FederationRecord {
                info,
                guardian_urls: urls,
                cors_proxy_url: None,
                soft_balance_cap_grains: 10_000_000_000,
                cached_subtrees: BTreeMap::new(),
                last_attested_epoch_id: 0,
                last_attested_epoch_timestamp: 0,
            },
        );
        engine.state.notes = init_notes;

        // 1. Mint limits pre-checked BEFORE allocating mint_claim_counters or posting /v1/mint/quote/xsl.
        let mint_low = engine.request_mint_quote(&fed_id, 9_999).await.unwrap_err();
        assert!(matches!(mint_low, ScrupleError::InvalidArgument(_)));
        let mint_high = engine
            .request_mint_quote(&fed_id, 500_001)
            .await
            .unwrap_err();
        assert!(matches!(mint_high, ScrupleError::InvalidArgument(_)));
        assert!(engine.state.mint_claim_counters.is_empty());
        assert!(transport.post_log.lock().unwrap().is_empty());

        // 2. Melt limits pre-checked BEFORE posting /v1/melt/quote/xsl.
        let melt_low = engine
            .melt_to_l1(&fed_id, &target_addr, 8_000, MeltSpeed::Batched)
            .await
            .unwrap_err();
        assert!(matches!(melt_low, ScrupleError::InvalidArgument(_)));
        let melt_high = engine
            .melt_to_l1(&fed_id, &target_addr, 500_001, MeltSpeed::Batched)
            .await
            .unwrap_err();
        assert!(matches!(melt_high, ScrupleError::InvalidArgument(_)));
        assert!(
            !transport
                .post_log
                .lock()
                .unwrap()
                .iter()
                .any(|p| p == "/v1/melt/quote/xsl"),
            "out-of-range melt must never POST /v1/melt/quote/xsl"
        );

        // 3. Fragmented notes consolidate via `/v1/swap` BEFORE requesting `/v1/melt/quote/xsl`.
        transport.post_log.lock().unwrap().clear();
        let sub = engine
            .melt_to_l1(&fed_id, &target_addr, 42_000, MeltSpeed::Batched)
            .await
            .unwrap();
        assert_eq!(sub.quote.quote_id, "mq_m3_1");
        let log = transport.post_log.lock().unwrap().clone();
        let swap_pos = log
            .iter()
            .position(|p| p == "/v1/swap")
            .expect("expected pre-melt consolidation /v1/swap");
        let quote_pos = log
            .iter()
            .position(|p| p == "/v1/melt/quote/xsl")
            .expect("expected /v1/melt/quote/xsl");
        assert!(
            swap_pos < quote_pos,
            "consolidation /v1/swap (pos {swap_pos}) must happen BEFORE /v1/melt/quote/xsl (pos {quote_pos}): {log:?}"
        );
    }

    #[tokio::test]
    async fn m4_outgoing_id_safe_dismiss_and_zeroize_records() {
        use crate::ecash::state::StoredUnsentTipRecord;
        use zeroize::Zeroize;

        let info = make_test_3of4_fed_info(10);
        let fed_id = info.federation_id;
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "m4_dismiss".into(),
            Arc::new(BftMockTransport {
                honest_info: info.clone(),
                lying_info: info.clone(),
                lying_url_prefix: "https://none.invalid".into(),
            }),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();

        let make_rec = |id: &str, status: OutgoingTokenStatus| OutgoingTokenRecord {
            id: id.into(),
            fed_id,
            amount_grains: 10_000,
            fee_grains: 10,
            memo: "test".into(),
            token: "scashA_secret_bearer_token".into(),
            tree_id: 1,
            leaf_indices: vec![0],
            nullifiers_hex: vec!["ab".repeat(32)],
            created_at: 1_750_000_000,
            status,
            send_counter: Some(0),
            has_lock_descriptor: false,
        };

        engine.state.outgoing_tokens = vec![
            make_rec("out_unclaimed", OutgoingTokenStatus::Unclaimed),
            make_rec("out_claimed", OutgoingTokenStatus::Claimed),
            make_rec("out_reclaimed", OutgoingTokenStatus::Reclaimed),
        ];

        // Refuses to dismiss Unclaimed record.
        let err = engine.dismiss_outgoing("out_unclaimed").await.unwrap_err();
        assert!(matches!(err, ScrupleError::InvalidArgument(_)));
        assert_eq!(engine.state.outgoing_tokens.len(), 3);

        // Dismisses Claimed and Reclaimed records cleanly; returns Ok(false) for unknown IDs.
        assert!(engine.dismiss_outgoing("out_claimed").await.unwrap());
        assert!(engine.dismiss_outgoing("out_reclaimed").await.unwrap());
        assert!(!engine.dismiss_outgoing("out_missing").await.unwrap());
        assert_eq!(engine.state.outgoing_tokens.len(), 1);
        assert_eq!(engine.state.outgoing_tokens[0].id, "out_unclaimed");

        // Zeroize wipes bearer token & salt secrets.
        let mut out_rec = make_rec("out_z", OutgoingTokenStatus::Unclaimed);
        out_rec.zeroize();
        assert!(out_rec.token.is_empty());

        let mut tip_rec = StoredUnsentTipRecord {
            id: "tip_z".into(),
            recipient_pubkey: "00".repeat(32),
            fed_id: hex::encode(fed_id),
            amount_grains: 5_000,
            comment: "hi".into(),
            token: "scashA_secret_tip".into(),
            salt_hex: Some("aa".repeat(32)),
            gateway_url: Some("https://g0.mint.example".into()),
            locktime: 0,
            anonymous: false,
            created_at: 1_750_000_000,
            last_error: String::new(),
            target_event_id: None,
            target_coordinate: None,
            target_kind: None,
        };
        tip_rec.zeroize();
        assert!(tip_rec.token.is_empty());
        assert!(tip_rec.salt_hex.as_deref().unwrap_or_default().is_empty());
    }

    #[test]
    fn h4_sip0003_token_codec_enforces_no_whitespace_and_checksum_before_version() {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine as _;

        // SIP-0003 §3.6 Vector A (master = [0x11; 64], index = 1)
        const MASTER_A: [u8; 64] = [0x11; 64];
        const VECTOR_A1_TOKEN: &str = "xslsubAAQEAAABWn92CGnkCjd5NnzggqBeK-VCu4gHnmEUoxdy41lWLnFqzkd39vEQDiKW2KiwXiFR9dQGTaC92OHe0ypmtXupYToe9lA";
        const VECTOR_A1_SEED: &str = "569fdd821a79028dde4d9f3820a8178af950aee201e7984528c5dcb8d6558b9c5ab391ddfdbc440388a5b62a2c1788547d750193682f763877b4ca99ad5eea58";

        let derived = derive_sip0003_sub_seed(&MASTER_A, 1).unwrap();
        assert_eq!(hex::encode(derived.as_ref()), VECTOR_A1_SEED);
        let encoded = encode_sip0003_sub_seed_token(1, &derived).unwrap();
        assert_eq!(encoded.as_str(), VECTOR_A1_TOKEN);
        let (idx, decoded) = decode_sip0003_sub_seed_token(VECTOR_A1_TOKEN).unwrap();
        assert_eq!(idx, 1);
        assert_eq!(*decoded, *derived);

        // Strict SIP-0003 §3.4: leading/trailing/embedded whitespace MUST be rejected (no `.trim()`).
        assert!(decode_sip0003_sub_seed_token(&format!(" {VECTOR_A1_TOKEN}")).is_err());
        assert!(decode_sip0003_sub_seed_token(&format!("{VECTOR_A1_TOKEN} ")).is_err());
        assert!(decode_sip0003_sub_seed_token(&format!("{VECTOR_A1_TOKEN}\n")).is_err());
        assert!(decode_sip0003_sub_seed_token(&format!("\t{VECTOR_A1_TOKEN}\r\n")).is_err());

        // Strict SIP-0003 §3.4: checksum MUST be verified BEFORE inspecting payload version byte!
        // Flip version byte (raw[0] = 0x02) WITHOUT recomputing checksum -> MUST report checksum mismatch.
        let mut raw_bad_ver_bad_cksum = URL_SAFE_NO_PAD
            .decode(&VECTOR_A1_TOKEN[SUBSEED_TOKEN_PREFIX.len()..])
            .unwrap();
        raw_bad_ver_bad_cksum[0] = 0x02;
        let bad_ver_bad_cksum_tok = format!(
            "{SUBSEED_TOKEN_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(&raw_bad_ver_bad_cksum)
        );
        let err_cksum = decode_sip0003_sub_seed_token(&bad_ver_bad_cksum_tok)
            .unwrap_err()
            .to_string();
        assert!(
            err_cksum.contains("checksum"),
            "corrupted version byte with invalid checksum must fail on checksum BEFORE version, got: {err_cksum}"
        );

        // Now recompute a VALID checksum for version = 0x02 -> MUST reach version check and reject!
        let mut raw_bad_ver_good_cksum = raw_bad_ver_bad_cksum;
        let mut h = blake3::Hasher::new();
        h.update(DOMAIN_SUBSEED_TOKEN);
        h.update(&raw_bad_ver_good_cksum[..69]);
        let cksum = h.finalize();
        raw_bad_ver_good_cksum[69..73].copy_from_slice(&cksum.as_bytes()[..4]);
        let bad_ver_good_cksum_tok = format!(
            "{SUBSEED_TOKEN_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(&raw_bad_ver_good_cksum)
        );
        let err_ver = decode_sip0003_sub_seed_token(&bad_ver_good_cksum_tok)
            .unwrap_err()
            .to_string();
        assert!(
            err_ver.contains("version"),
            "valid checksum with unsupported version must report version error, got: {err_ver}"
        );
    }
}
