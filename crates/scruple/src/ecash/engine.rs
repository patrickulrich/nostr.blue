//! Cross-platform SIP-0002 Post-Quantum Federated Scruple eCash engine.
//!
//! All network I/O, AEAD storage, STARK proving, and timestamps go through
//! injected traits so the exact same state machine runs on Web WASM, Desktop,
//! and FOSS Android.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use rand::rngs::OsRng;
use rand::seq::SliceRandom;
use rand::RngCore;
use scruple_cash_core::{
    compute_commitment, compute_melt_bind_digest_with_refund, compute_mint_claim_digest,
    compute_note_id, compute_nullifier, compute_spend_digest, compute_swap_bind_digest,
    decrypt_recovery_hint, derive_hint_tag, derive_mint_claim_keypair, derive_multisig_keypair,
    derive_note_secret, encrypt_recovery_hint, mnemonic_to_master_seed, parse_bech32m_for_network,
    parse_mnemonic_24, sign_message, CheckStateRequest, CheckStateResponse, CompactNote,
    CustodyMode, FederationInfo, FederationStatus, Hash32, HintTag, LockAuthorization,
    LockDescriptor, LockWitness, MeltQuote, MeltQuoteRequest, MeltRequest, MeltResponse,
    MeltSpeed, MeltState, MerklePath, MerkleRootResponse, MerkleSubtreeResponse, MintOutputSpec,
    MintQuote, MintQuoteRequest, MintQuoteState, MintRequest, MintResponse,
    MonotonicCounterTracker, Network, NullifierState, P2pkLock, P2pkWitness,
    RecoveryHintEnvelope, RestoreRequest, RestoreResponse, SwapRequest, SwapResponse, TokenV1,
    ADDR_VERSION_MULTISIG_SQISIGN_L1, BEARER_LOCK_HASH, DUST_FLOOR, MAX_CHECKSTATE_BATCH,
    MAX_SWAP_INPUTS, PK_LEN, SUITE_PQ_STARK_BLAKE3, TOKEN_VERSION_V1,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::crypto_envelope::{open_json, seal_json};
use crate::ecash::attest::{
    federation_info_quorum_digest, verify_and_extract_subtree_path, verify_federation_info,
    verify_merkle_root_response, verify_mint_quote_sigs, verify_mint_response,
    verify_swap_response,
};
use crate::ecash::url::canonicalize_guardian_url;
use crate::ecash::state::{
    CompletedReceiveEntry, EcashNote, EcashNoteState, EcashTxKind, EcashTxRecord, EcashWalletState,
    FederationRecord, OutgoingTokenRecord, OutgoingTokenStatus, PendingMeltRecord,
    PendingMintQuoteRecord, PendingOutputNote, PendingReceiveRecord, PendingSendRecord,
};
use crate::ecash::token::strip_token_uri_prefix;
use crate::error::{ScrupleError, ScrupleResult};
use crate::traits::{
    HttpResponse, ScrupleClock, ScrupleStorage, ScrupleTransport, StarkInputWitnessDto,
    StarkOutputWitnessDto, StarkProveRequest, StarkProverBackend,
};
use crate::USER_LOCK_SQISIGN_ACCOUNT;

const STORAGE_DOMAIN_TAG: &str = "ecash_state_v1";
const SUBTREE_BUCKET_HEIGHT: u8 = 10;
const SUBTREE_BUCKET_SIZE: u32 = 1u32 << SUBTREE_BUCKET_HEIGHT;
const SUBTREE_SYNC_MAX_ATTEMPTS: usize = 4;
const CHECKSTATE_PADDING_MULTIPLE: usize = 32;
const RESTORE_PADDING_MULTIPLE: usize = 64;
const MAX_REASONABLE_SWAP_FEE_GRAINS: u64 = 100_000;
const MINT_AUTH_FAILED_CODE: u32 = 1007;
/// Default BIP-39 gap limit for SIP-0002 privacy-preserving `/v1/restore` scans.
pub const DEFAULT_RESTORE_GAP_LIMIT: u32 = 200;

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
}

/// Result of creating an outgoing `scashA...` bearer or P2PK token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendResult {
    pub token: String,
    pub amount_grains: u64,
    pub fee_grains: u64,
    pub change_grains: u64,
    pub fed_id_hex: String,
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

/// Summary returned by [`ScrupleEcashEngine::recover_pending`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecoverySummary {
    pub recovered_sends: Vec<SendResult>,
    pub recovered_mints: Vec<String>,
    pub recovered_receives: Vec<String>,
    pub recovered_melts: Vec<String>,
    pub errors: Vec<String>,
}

/// Summary returned by [`ScrupleEcashEngine::restore_federation`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreSummary {
    pub federation_id: String,
    pub trees_scanned: Vec<u32>,
    pub total_hints_found: usize,
    pub unspent_notes_restored: usize,
    pub restored_balance_grains: u64,
    pub next_counters: BTreeMap<u32, u32>,
}

struct DerivedHdOutput {
    secret: Zeroizing<Hash32>,
    note_id: Hash32,
    commitment: Hash32,
    recovery_hint: RecoveryHintEnvelope,
}

/// Cross-platform SIP-0002 post-quantum eCash engine.
pub struct ScrupleEcashEngine<T, S, P, C> {
    transport: Arc<T>,
    storage: Arc<S>,
    prover: Arc<P>,
    clock: Arc<C>,
    storage_key: String,
    master_seed: Zeroizing<[u8; 64]>,
    user_lock_pk: [u8; PK_LEN],
    user_lock_sk: Zeroizing<Vec<u8>>,
    state: EcashWalletState,
}

impl<T, S, P, C> ScrupleEcashEngine<T, S, P, C>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    P: StarkProverBackend,
    C: ScrupleClock,
{
    /// Open or initialize the encrypted SIP-0002 eCash engine from a 24-word BIP-39 phrase.
    pub async fn open_from_mnemonic(
        mnemonic_phrase: &str,
        network: Network,
        storage_key: String,
        transport: Arc<T>,
        storage: Arc<S>,
        prover: Arc<P>,
        clock: Arc<C>,
    ) -> ScrupleResult<Self> {
        let mnemonic = parse_mnemonic_24(mnemonic_phrase)
            .map_err(|e| ScrupleError::InvalidArgument(format!("24-word mnemonic required: {e}")))?;
        let master_seed = mnemonic_to_master_seed(&mnemonic, "");
        let state = match storage.load_blob(&storage_key).await? {
            Some(blob) if !blob.is_empty() => {
                let loaded: EcashWalletState = open_json(&master_seed, STORAGE_DOMAIN_TAG, &blob)?;
                if loaded.network != network {
                    return Err(ScrupleError::NetworkMismatch {
                        expected: network.to_string(),
                        actual: loaded.network.to_string(),
                    });
                }
                loaded
            }
            _ => EcashWalletState::new(network),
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
            user_lock_pk,
            user_lock_sk,
            state,
        })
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
    fn find_user_lock_sk(&self, pk: &[u8; PK_LEN]) -> Option<Zeroizing<Vec<u8>>> {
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
                }
            })
            .collect()
    }

    pub fn set_federation_cors_proxy(
        &mut self,
        fed_id: &Hash32,
        cors_proxy_url: Option<String>,
    ) -> ScrupleResult<()> {
        let cleaned = cors_proxy_url
            .map(|u| u.trim().trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty());
        self.federation_rec_mut(fed_id)?.cors_proxy_url = cleaned;
        Ok(())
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
        self.state.federations.remove(&hex::encode(fed_id));
        self.save().await
    }

    fn federation_rec(&self, fed_id: &Hash32) -> ScrupleResult<&FederationRecord> {
        let key = hex::encode(fed_id);
        self.state
            .federations
            .get(&key)
            .ok_or(ScrupleError::UnknownFederation(key))
    }

    fn federation_rec_mut(&mut self, fed_id: &Hash32) -> ScrupleResult<&mut FederationRecord> {
        let key = hex::encode(fed_id);
        self.state
            .federations
            .get_mut(&key)
            .ok_or(ScrupleError::UnknownFederation(key))
    }

    fn build_request_url(base_url: &str, path: &str, cors_proxy: Option<&str>) -> String {
        let target = format!("{}{path}", base_url.trim().trim_end_matches('/'));
        match cors_proxy.map(str::trim).filter(|p| !p.is_empty()) {
            Some(proxy) => format!("{}/{}", proxy.trim_end_matches('/'), target),
            None => target,
        }
    }

    async fn get_json_failover<R: DeserializeOwned>(
        &self,
        urls: &[String],
        cors_proxy: Option<&str>,
        path: &str,
        privacy: bool,
    ) -> ScrupleResult<R> {
        let mut last_err: Option<ScrupleError> = None;
        for base in urls {
            let url = Self::build_request_url(base, path, cors_proxy);
            let resp = if privacy {
                self.transport.privacy_get(&url).await
            } else {
                self.transport.get(&url).await
            };
            match resp {
                Ok(r) => match decode_gateway_response(r) {
                    Ok(v) => return Ok(v),
                    Err(e) if is_failover_error(&e) => last_err = Some(e),
                    Err(e) => return Err(e),
                },
                Err(e) => last_err = Some(ScrupleError::from(e)),
            }
        }
        Err(last_err.unwrap_or_else(|| ScrupleError::Transport("no guardian URLs configured".into())))
    }

    async fn post_json_failover<Req: Serialize, R: DeserializeOwned>(
        &self,
        urls: &[String],
        cors_proxy: Option<&str>,
        path: &str,
        body: &Req,
        privacy: bool,
    ) -> ScrupleResult<R> {
        let body_json = serde_json::to_string(body)
            .map_err(|e| ScrupleError::InvalidArgument(format!("serialize request: {e}")))?;
        let mut last_err: Option<ScrupleError> = None;
        for base in urls {
            let url = Self::build_request_url(base, path, cors_proxy);
            let resp = if privacy {
                self.transport.privacy_post_json(&url, &body_json).await
            } else {
                self.transport.post_json(&url, &body_json).await
            };
            match resp {
                Ok(r) => match decode_gateway_response(r) {
                    Ok(v) => return Ok(v),
                    Err(e) if is_failover_error(&e) => last_err = Some(e),
                    Err(e) => return Err(e),
                },
                Err(e) => last_err = Some(ScrupleError::from(e)),
            }
        }
        Err(last_err.unwrap_or_else(|| ScrupleError::Transport("no guardian URLs configured".into())))
    }

    async fn get_json_fanout<R: DeserializeOwned>(
        &self,
        urls: &[String],
        cors_proxy: Option<&str>,
        path: &str,
        privacy: bool,
    ) -> Vec<(String, ScrupleResult<R>)> {
        let futs = urls.iter().map(|base| {
            let base_owned = base.clone();
            let url = Self::build_request_url(base, path, cors_proxy);
            async move {
                let resp = if privacy {
                    self.transport.privacy_get(&url).await
                } else {
                    self.transport.get(&url).await
                };
                let res = match resp {
                    Ok(r) => decode_gateway_response(r),
                    Err(e) => Err(ScrupleError::from(e)),
                };
                (base_owned, res)
            }
        });
        futures::future::join_all(futs).await
    }

    async fn post_json_fanout<Req: Serialize, R: DeserializeOwned>(
        &self,
        urls: &[String],
        cors_proxy: Option<&str>,
        path: &str,
        body: &Req,
        privacy: bool,
    ) -> ScrupleResult<Vec<(String, ScrupleResult<R>)>> {
        let body_json = serde_json::to_string(body)
            .map_err(|e| ScrupleError::InvalidArgument(format!("serialize request: {e}")))?;
        let futs = urls.iter().map(|base| {
            let base_owned = base.clone();
            let url = Self::build_request_url(base, path, cors_proxy);
            let payload = body_json.clone();
            async move {
                let resp = if privacy {
                    self.transport.privacy_post_json(&url, &payload).await
                } else {
                    self.transport.post_json(&url, &payload).await
                };
                let res = match resp {
                    Ok(r) => decode_gateway_response(r),
                    Err(e) => Err(ScrupleError::from(e)),
                };
                (base_owned, res)
            }
        });
        Ok(futures::future::join_all(futs).await)
    }

    /// Fetch `GET /v1/info` across all `urls`, requiring `>= M` matching
    /// `federation_info_quorum_digest` responses in federated mode (`N > 1`).
    async fn fetch_quorum_federation_info(
        &self,
        urls: &[String],
        cors_proxy: Option<&str>,
        expected_fed_id: Option<&Hash32>,
    ) -> ScrupleResult<FederationInfo> {
        if urls.len() <= 1 {
            let info: FederationInfo = self
                .get_json_failover(urls, cors_proxy, "/v1/info", false)
                .await?;
            if info.network != self.state.network {
                return Err(ScrupleError::NetworkMismatch {
                    expected: self.state.network.to_string(),
                    actual: info.network.to_string(),
                });
            }
            if let Some(exp) = expected_fed_id
                && info.federation_id != *exp
            {
                return Err(ScrupleError::InvalidFederation(
                    "gateway returned mismatched federation_id".into(),
                ));
            }
            verify_federation_info(&info)?;
            return Ok(info);
        }

        let results = self
            .get_json_fanout::<FederationInfo>(urls, cors_proxy, "/v1/info", false)
            .await;
        let mut by_digest: BTreeMap<Hash32, (usize, FederationInfo)> = BTreeMap::new();
        let mut last_err: Option<ScrupleError> = None;

        for (_url, res) in results {
            match res {
                Ok(info) => {
                    if info.network != self.state.network {
                        last_err = Some(ScrupleError::NetworkMismatch {
                            expected: self.state.network.to_string(),
                            actual: info.network.to_string(),
                        });
                        continue;
                    }
                    if let Some(exp) = expected_fed_id
                        && info.federation_id != *exp
                    {
                        last_err = Some(ScrupleError::InvalidFederation(
                            "gateway returned mismatched federation_id".into(),
                        ));
                        continue;
                    }
                    if let Err(e) = verify_federation_info(&info) {
                        last_err = Some(e);
                        continue;
                    }
                    let digest = federation_info_quorum_digest(&info);
                    by_digest
                        .entry(digest)
                        .and_modify(|(count, existing)| {
                            *count += 1;
                            if info.epoch_id > existing.epoch_id {
                                *existing = info.clone();
                            }
                        })
                        .or_insert((1, info));
                }
                Err(e) => last_err = Some(e),
            }
        }

        if let Some((_, (count, info))) = by_digest.into_iter().max_by_key(|(_, (c, _))| *c) {
            let required = if info.custody.guardians_total > 1 {
                info.custody.threshold as usize
            } else {
                1
            };
            if count >= required {
                return Ok(info);
            }
            return Err(ScrupleError::InvalidAttestation(format!(
                "/v1/info quorum disagreement: highest matching count {count} < threshold {required}"
            )));
        }

        Err(last_err.unwrap_or_else(|| {
            ScrupleError::Transport("no guardian returned a valid /v1/info response".into())
        }))
    }

    /// Fetch `/v1/merkle/root/{tree_id}` with BFT quorum fanout (`>= N - M + 1` verified responses
    /// in federated mode) and bounded Epoch-0 bootstrap retries, returning the highest verified
    /// `(epoch_id, epoch_timestamp)` attestation.
    async fn fetch_verified_root(
        &self,
        info: &FederationInfo,
        urls: &[String],
        cors_proxy: Option<&str>,
        tree_id: u32,
        min_epoch_id: Option<u64>,
        min_epoch_ts: Option<u64>,
    ) -> ScrupleResult<MerkleRootResponse> {
        const MAX_ROOT_ATTEMPTS: usize = 5;
        let path = format!("/v1/merkle/root/{tree_id}");
        let min_honest = if info.custody.guardians_total > 1 && urls.len() > 1 {
            usize::from(
                info.custody
                    .guardians_total
                    .saturating_sub(info.custody.threshold)
                    .saturating_add(1),
            )
            .min(urls.len())
            .max(1)
        } else {
            1
        };

        let mut last_err: Option<ScrupleError> = None;
        for _attempt in 0..MAX_ROOT_ATTEMPTS {
            if urls.len() <= 1 {
                match self
                    .get_json_failover::<MerkleRootResponse>(urls, cors_proxy, &path, false)
                    .await
                {
                    Ok(r) => {
                        match verify_merkle_root_response(info, &r, min_epoch_id, min_epoch_ts) {
                            Ok(()) => return Ok(r),
                            Err(e) => last_err = Some(e),
                        }
                    }
                    Err(e) => last_err = Some(e),
                }
                continue;
            }

            let results = self
                .get_json_fanout::<MerkleRootResponse>(urls, cors_proxy, &path, false)
                .await;
            let mut verified: Vec<MerkleRootResponse> = Vec::new();
            for (_u, res) in results {
                match res {
                    Ok(r) => match verify_merkle_root_response(info, &r, min_epoch_id, min_epoch_ts)
                    {
                        Ok(()) => verified.push(r),
                        Err(e) => last_err = Some(e),
                    },
                    Err(e) => last_err = Some(e),
                }
            }
            if verified.len() >= min_honest {
                verified.sort_by_key(|r| (r.epoch_id, r.epoch_timestamp));
                if let Some(best) = verified.pop() {
                    return Ok(best);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            ScrupleError::InvalidAttestation(format!(
                "failed to reach {min_honest}-guardian verified root quorum for tree {tree_id}"
            ))
        }))
    }

    /// Fetch live federation proof-of-reserves JSON (`GET /v1/reserves`) for wallet inspection.
    pub async fn get_federation_reserves(&self, fed_id: &Hash32) -> ScrupleResult<serde_json::Value> {
        let rec = self.federation_rec(fed_id)?;
        self.get_json_failover(
            &rec.guardian_urls,
            rec.cors_proxy_url.as_deref(),
            "/v1/reserves",
            false,
        )
        .await
    }

    /// Join a SIP-0002 federation from one or more bootstrap guardian URLs,
    /// validating `3M > 2N` BFT quorum safety, `federation_id`, network match,
    /// multi-guardian `/v1/info` agreement, and ML-DSA-65 active Merkle root attestation.
    pub async fn join_federation(
        &mut self,
        bootstrap_urls: &[String],
        cors_proxy_url: Option<String>,
    ) -> ScrupleResult<FederationInfo> {
        let allow_loopback = self.state.network != Network::Mainnet || cfg!(test);
        let cleaned_bootstrap: Vec<String> = bootstrap_urls
            .iter()
            .filter_map(|u| normalize_guardian_url_for(u, allow_loopback))
            .collect();
        if cleaned_bootstrap.is_empty() {
            return Err(ScrupleError::InvalidArgument(
                "at least one valid HTTPS guardian URL is required".into(),
            ));
        }
        let proxy_clean = cors_proxy_url
            .map(|p| p.trim().trim_end_matches('/').to_string())
            .filter(|p| !p.is_empty());

        let bootstrap_info: FederationInfo = self
            .get_json_failover(&cleaned_bootstrap, proxy_clean.as_deref(), "/v1/info", false)
            .await?;
        if bootstrap_info.network != self.state.network {
            return Err(ScrupleError::NetworkMismatch {
                expected: self.state.network.to_string(),
                actual: bootstrap_info.network.to_string(),
            });
        }
        verify_federation_info(&bootstrap_info)?;

        let urls = resolve_guardian_urls(&bootstrap_info, &cleaned_bootstrap, allow_loopback)?;

        // In federated mode (N > 1), fan out `/v1/info` across all resolved guardians and
        // require `>= M` matching quorum digests before trusting fees/limits/custody.
        let mut info = if urls.len() > 1 {
            self.fetch_quorum_federation_info(
                &urls,
                proxy_clean.as_deref(),
                Some(&bootstrap_info.federation_id),
            )
            .await?
        } else {
            bootstrap_info
        };

        let root_resp = self
            .fetch_verified_root(&info, &urls, proxy_clean.as_deref(), info.trees.active_tree_id, None, None)
            .await?;

        let fed_key = hex::encode(info.federation_id);
        let (existing_cap, existing_subtrees, prev_epoch_id, prev_epoch_ts) = self
            .state
            .federations
            .get(&fed_key)
            .map(|r| {
                (
                    Some(r.soft_balance_cap_grains),
                    r.cached_subtrees.clone(),
                    r.last_attested_epoch_id,
                    r.last_attested_epoch_timestamp,
                )
            })
            .unwrap_or((None, BTreeMap::new(), 0, 0));

        if root_resp.epoch_id < prev_epoch_id || root_resp.epoch_timestamp < prev_epoch_ts {
            return Err(ScrupleError::InvalidAttestation(
                "attested Merkle root epoch regressed on join".into(),
            ));
        }

        info.epoch_id = root_resp.epoch_id;
        info.epoch_timestamp = root_resp.epoch_timestamp;

        self.state.federations.insert(
            fed_key,
            FederationRecord {
                info: info.clone(),
                guardian_urls: urls,
                cors_proxy_url: proxy_clean,
                soft_balance_cap_grains: existing_cap
                    .unwrap_or(self.state.default_soft_balance_cap_grains),
                cached_subtrees: existing_subtrees,
                last_attested_epoch_id: root_resp.epoch_id,
                last_attested_epoch_timestamp: root_resp.epoch_timestamp,
            },
        );
        self.save().await?;
        Ok(info)
    }

    /// Refresh `/v1/info` (with BFT quorum agreement) and ML-DSA-65 attested active Merkle root for `fed_id`.
    pub async fn sync_federation(
        &mut self,
        fed_id: &Hash32,
    ) -> ScrupleResult<(FederationInfo, MerkleRootResponse)> {
        let rec = self.federation_rec(fed_id)?.clone();
        let allow_loopback = self.state.network != Network::Mainnet || cfg!(test);
        let mut info = self
            .fetch_quorum_federation_info(
                &rec.guardian_urls,
                rec.cors_proxy_url.as_deref(),
                Some(fed_id),
            )
            .await?;

        // Refresh canonical guardian URLs when quorum-agreed guardian descriptors update.
        let updated_urls = resolve_guardian_urls(&info, &rec.guardian_urls, allow_loopback)
            .unwrap_or_else(|_| rec.guardian_urls.clone());

        let root_resp = self
            .fetch_verified_root(
                &info,
                &updated_urls,
                rec.cors_proxy_url.as_deref(),
                info.trees.active_tree_id,
                Some(rec.last_attested_epoch_id),
                Some(rec.last_attested_epoch_timestamp),
            )
            .await?;

        info.epoch_id = root_resp.epoch_id;
        info.epoch_timestamp = root_resp.epoch_timestamp;

        let target = self.federation_rec_mut(fed_id)?;
        target.info = info.clone();
        target.guardian_urls = updated_urls;
        target.last_attested_epoch_id = root_resp.epoch_id;
        target.last_attested_epoch_timestamp = root_resp.epoch_timestamp;
        self.save().await?;
        Ok((info, root_resp))
    }

    /// Reconcile local `Unspent` note states via padded multiples-of-32 `/v1/checkstate`.
    pub async fn sync_note_states(&mut self, fed_id: &Hash32) -> ScrupleResult<usize> {
        let mut by_tree: BTreeMap<u32, Vec<(usize, Hash32)>> = BTreeMap::new();
        for (idx, n) in self.state.notes.iter().enumerate() {
            if n.fed_id == *fed_id && n.state == EcashNoteState::Unspent {
                by_tree.entry(n.tree_id).or_default().push((idx, n.nullifier()?));
            }
        }
        let mut marked_spent = 0usize;
        for (tree_id, items) in by_tree {
            let nfs: Vec<Hash32> = items.iter().map(|(_, nf)| *nf).collect();
            let states = self.checkstate_padded(fed_id, tree_id, &nfs).await?;
            for ((note_idx, _), st) in items.into_iter().zip(states) {
                if matches!(st, NullifierState::Spent | NullifierState::Pruned) {
                    self.state.notes[note_idx].state = EcashNoteState::Spent;
                    marked_spent += 1;
                }
            }
        }

        // Also check unclaimed outgoing bearer tokens so redeemed tokens automatically
        // transition `Unclaimed -> Claimed`.
        let mut outgoing_by_tree: BTreeMap<u32, Vec<(usize, Hash32)>> = BTreeMap::new();
        for (idx, tok) in self.state.outgoing_tokens.iter().enumerate() {
            if tok.fed_id == *fed_id
                && tok.status == OutgoingTokenStatus::Unclaimed
                && let Some(nf_hex) = tok.nullifiers_hex.first()
                && let Ok(bytes) = hex::decode(nf_hex)
                && let Ok(nf) = <[u8; 32]>::try_from(bytes)
            {
                outgoing_by_tree.entry(tok.tree_id).or_default().push((idx, nf));
            }
        }
        let mut outgoing_updated = false;
        for (tree_id, items) in outgoing_by_tree {
            let nfs: Vec<Hash32> = items.iter().map(|(_, nf)| *nf).collect();
            if let Ok(states) = self.checkstate_padded(fed_id, tree_id, &nfs).await {
                for ((tok_idx, _), st) in items.into_iter().zip(states) {
                    if matches!(st, NullifierState::Spent | NullifierState::Pruned) {
                        self.state.outgoing_tokens[tok_idx].status = OutgoingTokenStatus::Claimed;
                        outgoing_updated = true;
                    }
                }
            }
        }
        if outgoing_updated {
            self.state.prune_outgoing_tokens();
        }

        if marked_spent > 0 || outgoing_updated {
            self.save().await?;
        }
        Ok(marked_spent)
    }

    async fn checkstate_padded(
        &self,
        fed_id: &Hash32,
        tree_id: u32,
        real_nullifiers: &[Hash32],
    ) -> ScrupleResult<Vec<NullifierState>> {
        if real_nullifiers.is_empty() {
            return Ok(Vec::new());
        }
        let rec = self.federation_rec(fed_id)?;
        let max_real = MAX_CHECKSTATE_BATCH - CHECKSTATE_PADDING_MULTIPLE;
        let mut out = Vec::with_capacity(real_nullifiers.len());
        let mut offset = 0usize;
        while offset < real_nullifiers.len() {
            let end = (offset + max_real).min(real_nullifiers.len());
            let slice = &real_nullifiers[offset..end];
            let (padded, real_positions) = build_padded_checkstate_batch(slice);
            let padded_len = padded.len();
            let req = CheckStateRequest {
                tree_id,
                nullifiers: padded,
            };
            if rec.info.custody.guardians_total > 1 && rec.guardian_urls.len() > 1 {
                // Multi-guardian BFT checkstate: require `>= M` agreement before
                // declaring any nullifier Spent/Pruned so a single Byzantine guardian
                // cannot wipe the user's local note balance.
                let results = self
                    .post_json_fanout::<_, CheckStateResponse>(
                        &rec.guardian_urls,
                        rec.cors_proxy_url.as_deref(),
                        "/v1/checkstate",
                        &req,
                        true,
                    )
                    .await?;
                let mut valid_responses: Vec<Vec<NullifierState>> = Vec::new();
                let mut last_err: Option<ScrupleError> = None;
                for (_u, res) in results {
                    match res {
                        Ok(r) if r.states.len() == padded_len => valid_responses.push(r.states),
                        Ok(r) => {
                            last_err = Some(ScrupleError::InvalidResponse(format!(
                                "checkstate returned {} states, expected {padded_len}",
                                r.states.len()
                            )));
                        }
                        Err(e) => last_err = Some(e),
                    }
                }
                let threshold = rec.info.custody.threshold as usize;
                let min_honest = usize::from(
                    rec.info
                        .custody
                        .guardians_total
                        .saturating_sub(rec.info.custody.threshold)
                        .saturating_add(1),
                )
                .min(rec.guardian_urls.len())
                .max(1);
                if valid_responses.len() < min_honest {
                    return Err(last_err.unwrap_or_else(|| {
                        ScrupleError::InvalidAttestation(format!(
                            "checkstate received {} valid responses < required {min_honest}",
                            valid_responses.len()
                        ))
                    }));
                }
                for pos in real_positions {
                    let spent_votes = valid_responses
                        .iter()
                        .filter(|s| matches!(s[pos], NullifierState::Spent | NullifierState::Pruned))
                        .count();
                    let pending_votes = valid_responses
                        .iter()
                        .filter(|s| matches!(s[pos], NullifierState::Pending))
                        .count();
                    if spent_votes >= threshold {
                        out.push(NullifierState::Spent);
                    } else if pending_votes >= threshold {
                        out.push(NullifierState::Pending);
                    } else {
                        out.push(NullifierState::Unspent);
                    }
                }
            } else {
                let resp: CheckStateResponse = self
                    .post_json_failover(
                        &rec.guardian_urls,
                        rec.cors_proxy_url.as_deref(),
                        "/v1/checkstate",
                        &req,
                        true,
                    )
                    .await?;
                if resp.states.len() != padded_len {
                    return Err(ScrupleError::InvalidResponse(format!(
                        "checkstate returned {} states, expected {padded_len}",
                        resp.states.len()
                    )));
                }
                for pos in real_positions {
                    out.push(resp.states[pos]);
                }
            }
            offset = end;
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // L1 Deposit Mint Quotes (`POST /v1/mint/quote/xsl`, `POST /v1/mint/xsl`)
    // -----------------------------------------------------------------------

    /// Request an L1 deposit quote from `fed_id`, binding a fresh deterministic SQIsign
    /// `claim_pubkey` and verifying `>= M` ML-DSA-65 guardian signatures.
    pub async fn request_mint_quote(
        &mut self,
        fed_id: &Hash32,
        amount_grains: u64,
    ) -> ScrupleResult<MintQuote> {
        if amount_grains < DUST_FLOOR {
            return Err(ScrupleError::DustOutput {
                amount: amount_grains,
                dust_floor: DUST_FLOOR,
            });
        }
        self.enforce_soft_cap(fed_id, amount_grains)?;
        let rec = self.federation_rec(fed_id)?.clone();

        let fed_key = hex::encode(fed_id);
        let claim_key_index = {
            let entry = self.state.mint_claim_counters.entry(fed_key).or_insert(0);
            let idx = *entry;
            *entry = idx
                .checked_add(1)
                .ok_or_else(|| ScrupleError::InvalidArgument("mint claim counter overflow".into()))?;
            idx
        };
        let (claim_pubkey, _sk) = derive_mint_claim_keypair(&self.master_seed, fed_id, claim_key_index);

        let quote: MintQuote = self
            .post_json_failover(
                &rec.guardian_urls,
                rec.cors_proxy_url.as_deref(),
                "/v1/mint/quote/xsl",
                &MintQuoteRequest {
                    amount_grains,
                    claim_pubkey,
                },
                false,
            )
            .await?;

        let (addr_ver, _) = parse_bech32m_for_network(&quote.address, self.state.network)?;
        if rec.info.custody.mode == CustodyMode::FederatedXsl2Tiered
            && addr_ver != ADDR_VERSION_MULTISIG_SQISIGN_L1
        {
            return Err(ScrupleError::InvalidResponse(
                "mint quote address is not v2 multisig for FederatedXsl2Tiered custody".into(),
            ));
        }
        if quote.amount_grains != amount_grains || quote.claim_pubkey != Some(claim_pubkey) {
            return Err(ScrupleError::InvalidResponse(
                "mint quote parameters do not match request".into(),
            ));
        }
        verify_mint_quote_sigs(&rec.info, &quote)?;

        self.state.pending_mint_quotes.insert(
            quote.quote_id.clone(),
            PendingMintQuoteRecord {
                fed_id: *fed_id,
                quote: quote.clone(),
                allocated_counter: None,
                claim_key_index: Some(claim_key_index),
                created_at: self.clock.now_secs(),
            },
        );
        self.save().await?;
        Ok(quote)
    }

    /// Poll the live status of a deposit mint quote, verifying its ML-DSA-65 signatures.
    pub async fn poll_mint_quote(
        &mut self,
        fed_id: &Hash32,
        quote_id: &str,
    ) -> ScrupleResult<MintQuote> {
        let rec = self.federation_rec(fed_id)?.clone();
        let path = format!("/v1/mint/quote/xsl/{quote_id}");
        let quote: MintQuote = self
            .get_json_failover(&rec.guardian_urls, rec.cors_proxy_url.as_deref(), &path, false)
            .await?;
        if quote.quote_id != quote_id {
            return Err(ScrupleError::InvalidResponse(
                "mint quote poll returned mismatched quote_id".into(),
            ));
        }
        verify_mint_quote_sigs(&rec.info, &quote)?;

        let existing = self.state.pending_mint_quotes.get(quote_id);
        let allocated_counter = existing.and_then(|r| r.allocated_counter);
        let claim_key_index = existing.and_then(|r| r.claim_key_index);
        let created_at = existing
            .map(|r| r.created_at)
            .unwrap_or_else(|| self.clock.now_secs());
        let additional_ids = quote.additional_quote_ids.clone();
        self.state.pending_mint_quotes.insert(
            quote.quote_id.clone(),
            PendingMintQuoteRecord {
                fed_id: *fed_id,
                quote: quote.clone(),
                allocated_counter,
                claim_key_index,
                created_at,
            },
        );
        // Track any supplemental/top-up quote IDs emitted by the federation, inheriting the
        // parent's SQIsign `claim_key_index` so they can be polled & claimed automatically.
        for extra_qid in additional_ids {
            if !self.state.pending_mint_quotes.contains_key(&extra_qid) {
                let extra_path = format!("/v1/mint/quote/xsl/{extra_qid}");
                if let Ok(extra_q) = self
                    .get_json_failover::<MintQuote>(
                        &rec.guardian_urls,
                        rec.cors_proxy_url.as_deref(),
                        &extra_path,
                        false,
                    )
                    .await
                    && extra_q.quote_id == extra_qid
                    && verify_mint_quote_sigs(&rec.info, &extra_q).is_ok()
                {
                    self.state.pending_mint_quotes.insert(
                        extra_qid,
                        PendingMintQuoteRecord {
                            fed_id: *fed_id,
                            quote: extra_q,
                            allocated_counter: None,
                            claim_key_index,
                            created_at: self.clock.now_secs(),
                        },
                    );
                }
            }
        }
        self.save().await?;
        Ok(quote)
    }

    /// Claim eCash notes for a `PAID` (or retry-after-drop `ISSUED`) mint quote.
    pub async fn claim_mint_quote(
        &mut self,
        fed_id: &Hash32,
        quote_id: &str,
    ) -> ScrupleResult<(EcashNote, MintResponse)> {
        let quote = self.poll_mint_quote(fed_id, quote_id).await?;
        let allocated = self
            .state
            .pending_mint_quotes
            .get(quote_id)
            .and_then(|r| r.allocated_counter);

        if quote.state != MintQuoteState::Paid
            && !(quote.state == MintQuoteState::Issued && allocated.is_some())
        {
            return Err(ScrupleError::InvalidArgument(format!(
                "mint quote {quote_id} is {:?}, expected PAID",
                quote.state
            )));
        }

        let expected_claim_pk = quote.claim_pubkey.ok_or_else(|| {
            ScrupleError::LegacyUnboundQuote(format!("quote {quote_id} has no bound claim_pubkey"))
        })?;
        let claim_sk = self.resolve_mint_claim_secret(fed_id, quote_id, &expected_claim_pk)?;

        let credited = quote.credited_grains;
        if quote.state == MintQuoteState::Paid {
            self.enforce_soft_cap(fed_id, credited)?;
        }

        let (info, _root) = self.sync_federation(fed_id).await?;
        let (tree_id, counter) = match allocated {
            Some(pair) => pair,
            None => {
                let tid = info.trees.active_tree_id;
                let c = self.state.counters.allocate_next(fed_id, tid)?;
                if let Some(pq) = self.state.pending_mint_quotes.get_mut(quote_id) {
                    pq.allocated_counter = Some((tid, c));
                }
                self.save().await?;
                (tid, c)
            }
        };

        let derived = self.derive_hd_output(fed_id, tree_id, counter, credited)?;
        let outputs = vec![MintOutputSpec {
            amount: credited,
            lock_hash: BEARER_LOCK_HASH,
            note_id: derived.note_id,
            recovery_hint: Some(derived.recovery_hint.clone()),
        }];
        let digest = compute_mint_claim_digest(fed_id, quote_id, tree_id, credited, &outputs);
        let claim_sig = sign_message(&claim_sk, &digest)?;

        let req = MintRequest {
            quote_id: quote_id.to_string(),
            tree_id,
            outputs,
            claim_sig: Some(claim_sig),
        };
        let rec = self.federation_rec(fed_id)?.clone();
        let resp: MintResponse = self
            .post_json_failover(
                &rec.guardian_urls,
                rec.cors_proxy_url.as_deref(),
                "/v1/mint/xsl",
                &req,
                false,
            )
            .await
            .map_err(|e| match e {
                ScrupleError::Api {
                    status: 401,
                    code: MINT_AUTH_FAILED_CODE,
                    detail,
                } => ScrupleError::MintAuthFailed(detail),
                other => other,
            })?;

        let known_root = verify_mint_response(
            &info,
            &resp,
            1,
            quote_id,
            tree_id,
            Some(rec.last_attested_epoch_id),
            Some(rec.last_attested_epoch_timestamp),
        )?;
        self.record_attested_epoch(fed_id, known_root.epoch_id, known_root.epoch_timestamp);
        let leaf_index = *resp
            .leaf_indices
            .first()
            .ok_or_else(|| ScrupleError::InvalidResponse("mint response missing leaf_index".into()))?;
        let (path, anchor_root) = self
            .fetch_verified_subtree_path(fed_id, tree_id, leaf_index, &derived.commitment, Some(&known_root))
            .await?;

        let note = self.insert_unspent_note_if_absent(
            *fed_id,
            tree_id,
            leaf_index,
            credited,
            BEARER_LOCK_HASH,
            *derived.secret,
            Some(counter),
            path,
            anchor_root,
        );
        self.state.pending_mint_quotes.remove(quote_id);
        self.state.push_tx_history_dedup(EcashTxRecord {
            id: format!("mint:{quote_id}"),
            kind: EcashTxKind::MintDeposit,
            fed_id_hex: hex::encode(fed_id),
            amount_grains: credited,
            fee_grains: 0,
            timestamp: self.clock.now_secs(),
            memo: format!("Deposit quote {quote_id}"),
            reference: quote.l1_txid.map(hex::encode).or_else(|| Some(quote_id.to_string())),
            counterparty_pubkey: None,
        });
        self.save().await?;
        Ok((note, resp))
    }

    fn resolve_mint_claim_secret(
        &self,
        fed_id: &Hash32,
        quote_id: &str,
        expected_pk: &[u8; PK_LEN],
    ) -> ScrupleResult<Zeroizing<Vec<u8>>> {
        if let Some(idx) = self
            .state
            .pending_mint_quotes
            .get(quote_id)
            .and_then(|r| r.claim_key_index)
        {
            let (pk, sk) = derive_mint_claim_keypair(&self.master_seed, fed_id, idx);
            if pk == *expected_pk {
                return Ok(sk);
            }
        }
        let current = self
            .state
            .mint_claim_counters
            .get(&hex::encode(fed_id))
            .copied()
            .unwrap_or(0);
        for idx in 0..=current.saturating_add(64).min(256) {
            let (pk, sk) = derive_mint_claim_keypair(&self.master_seed, fed_id, idx);
            if pk == *expected_pk {
                return Ok(sk);
            }
        }
        Err(ScrupleError::MintAuthFailed(format!(
            "wallet does not own SQIsign claim key for mint quote {quote_id}"
        )))
    }

    // -----------------------------------------------------------------------
    // Sending Bearer & P2PK eCash (`POST /v1/swap` -> `scashA...`)
    // -----------------------------------------------------------------------

    /// Send an exact bearer `scashA...` token on `fed_id`.
    pub async fn send_bearer(
        &mut self,
        fed_id: &Hash32,
        amount_grains: u64,
        memo: &str,
    ) -> ScrupleResult<SendResult> {
        self.send_internal(fed_id, amount_grains, memo, None, None, EcashTxKind::SendBearer)
            .await
    }

    /// Send an exact P2PK-locked `scashA...` token (for `kind:9322` Scruple Tips or
    /// Marketplace merchant payments) with optional context-bound `secret_override`.
    pub async fn send_p2pk(
        &mut self,
        fed_id: &Hash32,
        amount_grains: u64,
        receiver_pk: [u8; PK_LEN],
        locktime: u64,
        secret_override: Option<Hash32>,
        memo: &str,
    ) -> ScrupleResult<SendResult> {
        let refund_pk = if locktime > 0 {
            self.user_lock_pk
        } else {
            [0u8; PK_LEN]
        };
        let lock = LockDescriptor::P2pk(P2pkLock {
            receiver_pk,
            locktime,
            refund_pk,
        });
        self.send_internal(
            fed_id,
            amount_grains,
            memo,
            Some(lock),
            secret_override,
            EcashTxKind::SendTip,
        )
        .await
    }

    async fn send_internal(
        &mut self,
        fed_id: &Hash32,
        amount_grains: u64,
        memo: &str,
        lock_descriptor: Option<LockDescriptor>,
        secret_override: Option<Hash32>,
        tx_kind: EcashTxKind,
    ) -> ScrupleResult<SendResult> {
        if amount_grains == 0 {
            return Err(ScrupleError::InvalidArgument(
                "send amount must be >= 1 grain".into(),
            ));
        }
        let _ = self.sync_note_states(fed_id).await;
        let (info, root_resp) = self.sync_federation(fed_id).await?;
        let swap_fee = info.fees.swap_fee_grains;
        if swap_fee > MAX_REASONABLE_SWAP_FEE_GRAINS {
            return Err(ScrupleError::InvalidResponse(format!(
                "swap_fee_grains {swap_fee} exceeds safety cap {MAX_REASONABLE_SWAP_FEE_GRAINS}"
            )));
        }
        if amount_grains <= swap_fee {
            return Err(ScrupleError::InvalidArgument(format!(
                "amount {amount_grains} grains must exceed swap fee ({swap_fee} grains)"
            )));
        }
        let needed = amount_grains
            .checked_add(swap_fee)
            .ok_or_else(|| ScrupleError::InvalidArgument("send amount overflow".into()))?;

        // Transparently auto-consolidate if the federation has enough total balance
        // across >4 notes or multiple trees so fragmented wallets never fail with InsufficientFunds.
        let selected = match self.select_unspent_notes(fed_id, needed) {
            Ok(sel) => sel,
            Err(ScrupleError::InsufficientFunds { available, .. }) if available >= needed => {
                let _ = self.consolidate_notes_until(fed_id, needed).await?;
                self.select_unspent_notes(fed_id, needed)?
            }
            Err(e) => return Err(e),
        };
        let in_tree_id = selected[0].tree_id;
        let out_tree_id = info.trees.active_tree_id;
        let total_in: u64 = selected.iter().map(|n| n.amount).sum();
        let change_grains = total_in - needed;

        let mut input_nullifiers = Vec::with_capacity(selected.len());
        let mut input_note_ids = Vec::with_capacity(selected.len());
        for n in &selected {
            input_nullifiers.push(n.nullifier()?);
            input_note_ids.push(n.id.clone());
        }

        // Put sender HD change FIRST (index 0) so `recovery_hints[0]` aligns with `leaf_indices[0]`.
        let mut out_commitments = Vec::new();
        let mut recovery_hints = Vec::new();
        let mut change_counter = None;
        if change_grains > 0 {
            let cc = self.state.counters.allocate_next(fed_id, out_tree_id)?;
            let derived = self.derive_hd_output(fed_id, out_tree_id, cc, change_grains)?;
            out_commitments.push(derived.commitment);
            recovery_hints.push(derived.recovery_hint);
            change_counter = Some(cc);
        }

        let mut recip_secret = Zeroizing::new([0u8; 32]);
        match secret_override {
            Some(s) => recip_secret.copy_from_slice(&s),
            None => OsRng.fill_bytes(recip_secret.as_mut()),
        }
        let recip_note_id = compute_note_id(&recip_secret);
        let recip_lock_hash = lock_descriptor
            .as_ref()
            .map(LockDescriptor::lock_hash)
            .unwrap_or(BEARER_LOCK_HASH);
        let recip_cm = compute_commitment(
            fed_id,
            out_tree_id,
            amount_grains,
            &recip_lock_hash,
            &recip_note_id,
        )?;
        out_commitments.push(recip_cm);

        let request_id = random_request_id("swap_send");
        let bind_digest = compute_swap_bind_digest(&request_id, &recovery_hints);
        let gateway_url = self
            .federation_rec(fed_id)?
            .guardian_urls
            .first()
            .cloned()
            .unwrap_or_default();

        // Write-ahead persist BEFORE STARK proving or calling `POST /v1/swap`.
        let pending = PendingSendRecord {
            request_id: request_id.clone(),
            fed_id: *fed_id,
            suite_id: info.suite_id,
            gateway_url,
            in_tree_id,
            out_tree_id,
            input_note_ids: input_note_ids.clone(),
            input_nullifiers,
            change_counter,
            change_amount: change_grains,
            recipient_secret: *recip_secret,
            recipient_amount: amount_grains,
            recipient_lock_desc: lock_descriptor.map(|d| d.to_bytes()),
            out_commitments,
            bind_digest,
            recovery_hints,
            fee_grains: swap_fee,
            memo: memo.to_string(),
            is_migration: false,
            is_consolidation: false,
        };
        self.set_notes_state(
            &input_note_ids,
            EcashNoteState::PendingSend {
                request_id: request_id.clone(),
            },
        );
        self.state.pending_sends.insert(request_id.clone(), pending);
        self.save().await?;

        self.resume_pending_send_inner(&request_id, Some((info, root_resp)), tx_kind)
            .await
    }

    pub async fn resume_pending_send(&mut self, request_id: &str) -> ScrupleResult<SendResult> {
        self.resume_pending_send_inner(request_id, None, EcashTxKind::SendBearer)
            .await
    }

    async fn resume_pending_send_inner(
        &mut self,
        request_id: &str,
        pre_synced: Option<(FederationInfo, MerkleRootResponse)>,
        tx_kind: EcashTxKind,
    ) -> ScrupleResult<SendResult> {
        let rec = self
            .state
            .pending_sends
            .get(request_id)
            .cloned()
            .ok_or_else(|| ScrupleError::InvalidArgument(format!("unknown pending send {request_id}")))?;
        let fed_id = rec.fed_id;
        let (info, synced_root) = match pre_synced {
            Some(pair) => pair,
            None => self.sync_federation(&fed_id).await?,
        };

        let effective_tx_kind = if rec.is_migration {
            EcashTxKind::TreeMigration
        } else if rec.is_consolidation {
            EcashTxKind::Consolidation
        } else {
            tx_kind
        };
        let is_internal_self_swap = rec.is_migration || rec.is_consolidation || rec.recipient_amount == 0;

        let selected = self.load_notes_by_ids(&rec.input_note_ids)?;
        let (input_dtos, nullifiers, in_lock_hashes, anchor_root) = self
            .prepare_input_witness_dtos(&fed_id, rec.in_tree_id, &selected, Some(&synced_root))
            .await?;

        let mut output_dtos = Vec::with_capacity(rec.out_commitments.len());
        let mut change_secret_opt = None;
        if let Some(cc) = rec.change_counter {
            let change_secret = derive_note_secret(&self.master_seed, &fed_id, rec.out_tree_id, cc);
            output_dtos.push(StarkOutputWitnessDto {
                out_note_id_hex: hex::encode(compute_note_id(&change_secret)),
                out_amount: rec.change_amount,
                out_lock_hash_hex: hex::encode(BEARER_LOCK_HASH),
            });
            change_secret_opt = Some(*change_secret);
        }

        let recip_lock_hash = match &rec.recipient_lock_desc {
            Some(bytes) => LockDescriptor::from_bytes(bytes)?.lock_hash(),
            None => BEARER_LOCK_HASH,
        };
        let recip_note_id = compute_note_id(&rec.recipient_secret);
        let recip_output_pos = output_dtos.len();
        if !is_internal_self_swap {
            output_dtos.push(StarkOutputWitnessDto {
                out_note_id_hex: hex::encode(recip_note_id),
                out_amount: rec.recipient_amount,
                out_lock_hash_hex: hex::encode(recip_lock_hash),
            });
        }

        let prove_req = StarkProveRequest {
            federation_id_hex: hex::encode(fed_id),
            in_tree_id: rec.in_tree_id,
            out_tree_id: rec.out_tree_id,
            anchor_root_hex: hex::encode(anchor_root),
            nullifiers_hex: nullifiers.iter().map(hex::encode).collect(),
            out_commitments_hex: rec.out_commitments.iter().map(hex::encode).collect(),
            in_lock_hashes_hex: in_lock_hashes.iter().map(hex::encode).collect(),
            melt_amount: 0,
            fee: rec.fee_grains,
            bind_digest_hex: hex::encode(rec.bind_digest),
            inputs: input_dtos,
            outputs: output_dtos,
        };
        let stark_proof_b64 = self.prover.prove_swap_melt(&prove_req).await?;

        let swap_req = SwapRequest {
            request_id: rec.request_id.clone(),
            in_tree_id: rec.in_tree_id,
            out_tree_id: rec.out_tree_id,
            anchor_root,
            nullifiers,
            out_commitments: rec.out_commitments.clone(),
            in_lock_hashes,
            fee: rec.fee_grains,
            bind_digest: rec.bind_digest,
            stark_proof_b64,
            lock_witnesses: Vec::new(),
            recovery_hints: rec.recovery_hints.clone(),
        };

        let fed_rec = self.federation_rec(&fed_id)?.clone();
        let swap_resp: SwapResponse = self
            .post_json_failover(
                &fed_rec.guardian_urls,
                fed_rec.cors_proxy_url.as_deref(),
                "/v1/swap",
                &swap_req,
                false,
            )
            .await?;

        let swap_known_root = verify_swap_response(
            &info,
            &swap_resp,
            rec.out_commitments.len(),
            &rec.request_id,
            rec.out_tree_id,
            Some(fed_rec.last_attested_epoch_id),
            Some(fed_rec.last_attested_epoch_timestamp),
        )?;

        self.record_attested_epoch(&fed_id, swap_known_root.epoch_id, swap_known_root.epoch_timestamp);

        let recip_leaf_opt = if !is_internal_self_swap {
            let recip_leaf = *swap_resp
                .leaf_indices
                .get(recip_output_pos)
                .ok_or_else(|| ScrupleError::InvalidResponse("missing recipient leaf_index".into()))?;
            let recip_cm = compute_commitment(
                &fed_id,
                rec.out_tree_id,
                rec.recipient_amount,
                &recip_lock_hash,
                &recip_note_id,
            )?;
            let _ = self
                .fetch_verified_subtree_path(
                    &fed_id,
                    rec.out_tree_id,
                    recip_leaf,
                    &recip_cm,
                    Some(&swap_known_root),
                )
                .await?;
            Some(recip_leaf)
        } else {
            None
        };

        let verified_change = if let (Some(cc), Some(change_secret)) = (rec.change_counter, change_secret_opt) {
            let change_leaf = *swap_resp
                .leaf_indices
                .first()
                .ok_or_else(|| ScrupleError::InvalidResponse("missing change leaf_index".into()))?;
            let change_cm = compute_commitment(
                &fed_id,
                rec.out_tree_id,
                rec.change_amount,
                &BEARER_LOCK_HASH,
                &compute_note_id(&change_secret),
            )?;
            let (change_path, change_root) = self
                .fetch_verified_subtree_path(
                    &fed_id,
                    rec.out_tree_id,
                    change_leaf,
                    &change_cm,
                    Some(&swap_known_root),
                )
                .await?;
            Some((cc, change_secret, change_leaf, change_path, change_root))
        } else {
            None
        };

        self.set_notes_state(&rec.input_note_ids, EcashNoteState::Spent);
        if let Some((cc, change_secret, change_leaf, change_path, change_root)) = verified_change {
            let _ = self.insert_unspent_note_if_absent(
                fed_id,
                rec.out_tree_id,
                change_leaf,
                rec.change_amount,
                BEARER_LOCK_HASH,
                change_secret,
                Some(cc),
                change_path,
                change_root,
            );
        }

        self.state.pending_sends.remove(request_id);
        let logged_amount = if is_internal_self_swap {
            rec.change_amount
        } else {
            rec.recipient_amount
        };
        let now_secs = self.clock.now_secs();
        let token = if let Some(recip_leaf) = recip_leaf_opt {
            let encoded = TokenV1 {
                version: TOKEN_VERSION_V1,
                suite_id: rec.suite_id,
                fed_id,
                gateway_url: rec.gateway_url,
                memo: rec.memo.clone(),
                notes: vec![CompactNote {
                    tree_id: rec.out_tree_id,
                    leaf_index: recip_leaf,
                    amount: rec.recipient_amount,
                    secret: rec.recipient_secret,
                    lock_desc: rec.recipient_lock_desc.clone(),
                }],
            }
            .encode_string()?;

            // Track outgoing bearer tokens so the user can check claim status,
            // re-copy QR, or 1-click Cancel & Reclaim back to Spending balance.
            if rec.recipient_lock_desc.is_none() && effective_tx_kind == EcashTxKind::SendBearer {
                let recip_cm = compute_commitment(
                    &fed_id,
                    rec.out_tree_id,
                    rec.recipient_amount,
                    &BEARER_LOCK_HASH,
                    &recip_note_id,
                )?;
                let recip_nf =
                    compute_nullifier(&fed_id, rec.out_tree_id, &recip_cm, &rec.recipient_secret);
                let out_id = self.state.allocate_local_id("out");
                self.state.outgoing_tokens.insert(
                    0,
                    OutgoingTokenRecord {
                        id: out_id,
                        fed_id,
                        amount_grains: rec.recipient_amount,
                        fee_grains: rec.fee_grains,
                        memo: rec.memo.clone(),
                        token: encoded.clone(),
                        tree_id: rec.out_tree_id,
                        leaf_indices: vec![recip_leaf],
                        nullifiers_hex: vec![hex::encode(recip_nf)],
                        created_at: now_secs,
                        status: OutgoingTokenStatus::Unclaimed,
                    },
                );
                self.state.prune_outgoing_tokens();
            }
            encoded
        } else {
            String::new()
        };

        self.state.push_tx_history_dedup(EcashTxRecord {
            id: format!("send:{}", rec.request_id),
            kind: effective_tx_kind,
            fed_id_hex: hex::encode(fed_id),
            amount_grains: logged_amount,
            fee_grains: rec.fee_grains,
            timestamp: now_secs,
            memo: rec.memo,
            reference: Some(rec.request_id.clone()),
            counterparty_pubkey: None,
        });
        self.save().await?;

        Ok(SendResult {
            token,
            amount_grains: logged_amount,
            fee_grains: rec.fee_grains,
            change_grains: rec.change_amount,
            fed_id_hex: hex::encode(fed_id),
            swap: swap_resp,
        })
    }

    // -----------------------------------------------------------------------
    // Receiving (Mandatory Swap-on-Receipt for Bearer & P2PK `scashA...`)
    // -----------------------------------------------------------------------

    /// Claim a bearer or P2PK-locked `scashA...` token via mandatory swap-on-receipt
    /// into a fresh seed-derived HD note with encrypted recovery hint.
    ///
    /// Supports rotated SQIsign tip keys (`0..=active_lock_key_index`), bounded replay
    /// caching (`completed_receives`), and conflict reconciliation on `409/4002`.
    pub async fn receive_token(&mut self, raw_token: &str) -> ScrupleResult<(EcashNote, SwapResponse)> {
        self.receive_tokens_internal(&[raw_token], false, EcashTxKind::Receive)
            .await
    }

    /// Batch-claim multiple `scashA...` tokens belonging to the same federation and tree
    /// (up to `MAX_SWAP_INPUTS = 4` total notes) in a single STARK swap proof.
    pub async fn receive_tokens_batch(
        &mut self,
        raw_tokens: &[String],
    ) -> ScrupleResult<(EcashNote, SwapResponse)> {
        let refs: Vec<&str> = raw_tokens.iter().map(String::as_str).collect();
        self.receive_tokens_internal(&refs, false, EcashTxKind::Receive)
            .await
    }

    /// 1-click cancel & reclaim an unclaimed locally created outgoing bearer token
    /// back into the wallet's Spending balance.
    pub async fn reclaim_outgoing(
        &mut self,
        outgoing_id: &str,
    ) -> ScrupleResult<(EcashNote, SwapResponse)> {
        let rec = self
            .state
            .outgoing_tokens
            .iter()
            .find(|t| t.id == outgoing_id)
            .cloned()
            .ok_or_else(|| {
                ScrupleError::InvalidArgument(format!("unknown outgoing token {outgoing_id}"))
            })?;
        if rec.status != OutgoingTokenStatus::Unclaimed {
            return Err(ScrupleError::InvalidArgument(
                "outgoing token is already claimed or reclaimed".into(),
            ));
        }
        match self
            .receive_tokens_internal(&[rec.token.as_str()], false, EcashTxKind::Reclaim)
            .await
        {
            Ok(ok) => {
                if let Some(entry) = self
                    .state
                    .outgoing_tokens
                    .iter_mut()
                    .find(|t| t.id == outgoing_id)
                {
                    entry.status = OutgoingTokenStatus::Reclaimed;
                }
                self.state.prune_outgoing_tokens();
                self.save().await?;
                Ok(ok)
            }
            Err(err) => {
                if matches!(
                    &err,
                    ScrupleError::Api { status: 409, .. } | ScrupleError::Api { code: 4002, .. }
                ) {
                    if let Some(entry) = self
                        .state
                        .outgoing_tokens
                        .iter_mut()
                        .find(|t| t.id == outgoing_id)
                    {
                        entry.status = OutgoingTokenStatus::Claimed;
                    }
                    self.state.prune_outgoing_tokens();
                    let _ = self.save().await;
                    return Err(ScrupleError::InvalidArgument(
                        "this token was already claimed by its recipient".into(),
                    ));
                }
                Err(err)
            }
        }
    }

    /// Reclaim an expired P2PK-locked token (e.g., an unclaimed or failed tip) using
    /// `P2pkWitness::Refund` once `locktime` has elapsed.
    pub async fn reclaim_expired_p2pk(
        &mut self,
        raw_token: &str,
    ) -> ScrupleResult<(EcashNote, SwapResponse)> {
        self.receive_tokens_internal(&[raw_token], true, EcashTxKind::Reclaim)
            .await
    }

    async fn receive_tokens_internal(
        &mut self,
        raw_tokens: &[&str],
        allow_p2pk_refund: bool,
        activity_kind: EcashTxKind,
    ) -> ScrupleResult<(EcashNote, SwapResponse)> {
        if raw_tokens.is_empty() {
            return Err(ScrupleError::InvalidArgument(
                "at least one token is required".into(),
            ));
        }

        let mut decoded_tokens = Vec::with_capacity(raw_tokens.len());
        let mut stripped_tokens = Vec::with_capacity(raw_tokens.len());
        for raw in raw_tokens {
            let stripped = strip_token_uri_prefix(raw);
            let tok = TokenV1::decode_string(stripped)?;
            if tok.suite_id != SUITE_PQ_STARK_BLAKE3 {
                return Err(ScrupleError::InvalidArgument(format!(
                    "unsupported token suite_id 0x{:02x}",
                    tok.suite_id
                )));
            }
            if tok.notes.is_empty() {
                return Err(ScrupleError::InvalidArgument("token contains no notes".into()));
            }
            stripped_tokens.push(stripped);
            decoded_tokens.push(tok);
        }

        let fed_id = decoded_tokens[0].fed_id;
        let fed_key = hex::encode(fed_id);
        if !self.state.federations.contains_key(&fed_key) {
            return Err(ScrupleError::UnknownFederation(fed_key));
        }
        if decoded_tokens.iter().any(|t| t.fed_id != fed_id) {
            return Err(ScrupleError::InvalidArgument(
                "all batched tokens must belong to the same federation".into(),
            ));
        }

        let in_tree_id = decoded_tokens[0].notes[0].tree_id;
        let all_notes: Vec<CompactNote> = decoded_tokens
            .iter()
            .flat_map(|t| t.notes.iter().cloned())
            .collect();
        if all_notes.is_empty() || all_notes.len() > MAX_SWAP_INPUTS {
            return Err(ScrupleError::InvalidArgument(format!(
                "token note count {} outside 1..={MAX_SWAP_INPUTS}",
                all_notes.len()
            )));
        }
        if all_notes.iter().any(|n| n.tree_id != in_tree_id) {
            return Err(ScrupleError::InvalidArgument(
                "all notes in a swap must belong to one tree_id".into(),
            ));
        }

        let now_secs = self.clock.now_secs();
        let mut parsed_locks: Vec<(usize, LockDescriptor, Zeroizing<Vec<u8>>, bool)> = Vec::new();
        let mut note_lock_hashes = Vec::with_capacity(all_notes.len());
        let mut pre_nullifiers = Vec::with_capacity(all_notes.len());
        let mut total_in = 0u64;

        for (idx, cn) in all_notes.iter().enumerate() {
            total_in = total_in
                .checked_add(cn.amount)
                .ok_or_else(|| ScrupleError::InvalidArgument("token amount overflow".into()))?;
            let lock_hash = match &cn.lock_desc {
                Some(raw) => {
                    let desc = LockDescriptor::from_bytes(raw)?;
                    match &desc {
                        LockDescriptor::P2pk(p) => {
                            if let Some(sk) = self.find_user_lock_sk(&p.receiver_pk) {
                                parsed_locks.push((idx, desc.clone(), sk, false));
                            } else if allow_p2pk_refund {
                                if let Some(sk) = self.find_user_lock_sk(&p.refund_pk) {
                                    if p.locktime == 0 || now_secs < p.locktime {
                                        return Err(ScrupleError::InvalidArgument(format!(
                                            "P2PK refund locktime ({}) has not elapsed yet",
                                            p.locktime
                                        )));
                                    }
                                    parsed_locks.push((idx, desc.clone(), sk, true));
                                } else {
                                    return Err(ScrupleError::Crypto(
                                        "P2PK token does not match this wallet's lock or refund keys"
                                            .into(),
                                    ));
                                }
                            } else {
                                return Err(ScrupleError::Crypto(
                                    "P2PK token receiver_pk does not match this wallet's lock key"
                                        .into(),
                                ));
                            }
                        }
                        LockDescriptor::Htlc(_) => {
                            return Err(ScrupleError::InvalidArgument(
                                "HTLC-locked eCash (not yet supported)".into(),
                            ));
                        }
                    }
                    desc.lock_hash()
                }
                None => BEARER_LOCK_HASH,
            };
            let note_id = compute_note_id(&cn.secret);
            let cm = compute_commitment(&fed_id, in_tree_id, cn.amount, &lock_hash, &note_id)?;
            let nf = compute_nullifier(&fed_id, in_tree_id, &cm, &cn.secret);
            note_lock_hashes.push(lock_hash);
            pre_nullifiers.push(nf);
        }

        let pending_rx_key = if raw_tokens.len() == 1 {
            format!("{fed_key}:{in_tree_id}:{}", hex::encode(pre_nullifiers[0]))
        } else {
            let mut key = format!("{fed_key}:{in_tree_id}:batch");
            for nf in &pre_nullifiers {
                key.push(':');
                key.push_str(&hex::encode(nf)[..12]);
            }
            key
        };

        if self.state.completed_receives.contains_key(&pending_rx_key)
            || pre_nullifiers
                .iter()
                .all(|nf| self.state.claimed_nullifiers.contains(&hex::encode(nf)))
        {
            return Err(ScrupleError::InvalidArgument(
                "token has already been claimed by this wallet".into(),
            ));
        }

        let (info, synced_root) = self.sync_federation(&fed_id).await?;
        let swap_fee = info.fees.swap_fee_grains;
        if swap_fee > MAX_REASONABLE_SWAP_FEE_GRAINS {
            return Err(ScrupleError::InvalidResponse(
                "federation swap fee exceeds safety ceiling".into(),
            ));
        }
        if total_in <= swap_fee {
            return Err(ScrupleError::InvalidArgument(format!(
                "token amount {total_in} grains cannot cover swap fee ({swap_fee} grains)"
            )));
        }
        let out_amount = total_in - swap_fee;
        if activity_kind != EcashTxKind::Reclaim {
            self.enforce_soft_cap(&fed_id, out_amount)?;
        }

        // Fetch verified Merkle paths concurrently against ONE shared ML-DSA-65 attested anchor root.
        let specs: Vec<InputWitnessSpec> = all_notes
            .iter()
            .zip(&note_lock_hashes)
            .map(|(cn, &lock_hash)| InputWitnessSpec {
                secret: cn.secret,
                amount: cn.amount,
                leaf_index: cn.leaf_index,
                lock_hash,
            })
            .collect();
        let (input_dtos, _prepared_nfs, _prepared_locks, anchor_root) = self
            .prepare_input_witnesses_for_specs(&fed_id, in_tree_id, &specs, Some(&synced_root))
            .await?;

        let stored_token_str = if raw_tokens.len() == 1 {
            stripped_tokens[0].to_string()
        } else {
            String::new()
        };

        let (
            out_tree_id,
            rx_counter,
            request_id,
            effective_fee,
            effective_out,
            persisted_hints,
            persisted_bind,
        ) = if let Some(prev) = self.state.pending_receives.get(&pending_rx_key).cloned() {
            (
                prev.out_tree_id,
                prev.hd_counter,
                prev.request_id,
                prev.fee_grains,
                prev.out_amount,
                prev.recovery_hints,
                prev.bind_digest,
            )
        } else {
            let out_tid = info.trees.active_tree_id;
            let counter = self.state.counters.allocate_next(&fed_id, out_tid)?;
            let req_id = random_request_id("swap_rx");
            let derived = self.derive_hd_output(&fed_id, out_tid, counter, out_amount)?;
            let hints = vec![derived.recovery_hint];
            let bind = compute_swap_bind_digest(&req_id, &hints);
            self.state.pending_receives.insert(
                pending_rx_key.clone(),
                PendingReceiveRecord {
                    out_tree_id: out_tid,
                    hd_counter: counter,
                    request_id: req_id.clone(),
                    token_str: stored_token_str,
                    fee_grains: swap_fee,
                    out_amount,
                    out_commitments: vec![derived.commitment],
                    bind_digest: Some(bind),
                    recovery_hints: hints.clone(),
                },
            );
            self.save().await?;
            (out_tid, counter, req_id, swap_fee, out_amount, hints, Some(bind))
        };

        let derived = self.derive_hd_output(&fed_id, out_tree_id, rx_counter, effective_out)?;
        // Reuse persisted `recovery_hints` and `bind_digest` on retry so the
        // federation's idempotent `/v1/swap` lookup sees the exact original digest.
        let recovery_hints = if !persisted_hints.is_empty() {
            persisted_hints
        } else {
            vec![derived.recovery_hint]
        };
        let bind_digest =
            persisted_bind.unwrap_or_else(|| compute_swap_bind_digest(&request_id, &recovery_hints));
        let out_commitments = vec![derived.commitment];

        let mut lock_witnesses = Vec::new();
        if !parsed_locks.is_empty() {
            let spend_digest = compute_spend_digest(
                &fed_id,
                in_tree_id,
                out_tree_id,
                &pre_nullifiers,
                &out_commitments,
                0,
                effective_fee,
                &bind_digest,
            )?;
            for (input_index, desc, sk, is_refund) in parsed_locks {
                let sig = sign_message(&sk, &spend_digest)?;
                let witness = if is_refund {
                    LockWitness::P2pk(P2pkWitness::Refund { sig })
                } else {
                    LockWitness::P2pk(P2pkWitness::Receiver { sig })
                };
                lock_witnesses.push(LockAuthorization {
                    input_index,
                    descriptor: desc,
                    witness,
                });
            }
        }

        let prove_req = StarkProveRequest {
            federation_id_hex: fed_key.clone(),
            in_tree_id,
            out_tree_id,
            anchor_root_hex: hex::encode(anchor_root),
            nullifiers_hex: pre_nullifiers.iter().map(hex::encode).collect(),
            out_commitments_hex: out_commitments.iter().map(hex::encode).collect(),
            in_lock_hashes_hex: note_lock_hashes.iter().map(hex::encode).collect(),
            melt_amount: 0,
            fee: effective_fee,
            bind_digest_hex: hex::encode(bind_digest),
            inputs: input_dtos,
            outputs: vec![StarkOutputWitnessDto {
                out_note_id_hex: hex::encode(derived.note_id),
                out_amount: effective_out,
                out_lock_hash_hex: hex::encode(BEARER_LOCK_HASH),
            }],
        };
        let stark_proof_b64 = self.prover.prove_swap_melt(&prove_req).await?;

        let swap_req = SwapRequest {
            request_id: request_id.clone(),
            in_tree_id,
            out_tree_id,
            anchor_root,
            nullifiers: pre_nullifiers.clone(),
            out_commitments,
            in_lock_hashes: note_lock_hashes,
            fee: effective_fee,
            bind_digest,
            stark_proof_b64,
            lock_witnesses,
            recovery_hints,
        };
        let fed_rec = self.federation_rec(&fed_id)?.clone();
        let swap_resp: SwapResponse = match self
            .post_json_failover(
                &fed_rec.guardian_urls,
                fed_rec.cors_proxy_url.as_deref(),
                "/v1/swap",
                &swap_req,
                false,
            )
            .await
        {
            Ok(r) => r,
            Err(err) => {
                // Reconcile 409 / 4002 conflicts so spent tokens never remain stuck in `pending_receives`.
                if matches!(
                    &err,
                    ScrupleError::Api { status: 409, .. } | ScrupleError::Api { code: 4002, .. }
                ) && let Ok(states) = self
                    .checkstate_padded(&fed_id, in_tree_id, &pre_nullifiers)
                    .await
                    && states.iter().any(|st| matches!(st, NullifierState::Spent))
                {
                    self.state.pending_receives.remove(&pending_rx_key);
                    let _ = self.save().await;
                }
                return Err(err);
            }
        };

        let known_root = verify_swap_response(
            &info,
            &swap_resp,
            1,
            &request_id,
            out_tree_id,
            Some(fed_rec.last_attested_epoch_id),
            Some(fed_rec.last_attested_epoch_timestamp),
        )?;
        self.record_attested_epoch(&fed_id, known_root.epoch_id, known_root.epoch_timestamp);
        let new_leaf = *swap_resp
            .leaf_indices
            .first()
            .ok_or_else(|| ScrupleError::InvalidResponse("swap response missing leaf_index".into()))?;
        let (rx_path, rx_root) = self
            .fetch_verified_subtree_path(
                &fed_id,
                out_tree_id,
                new_leaf,
                &derived.commitment,
                Some(&known_root),
            )
            .await?;

        self.state.pending_receives.remove(&pending_rx_key);
        let pre_nf_hex: Vec<String> = pre_nullifiers.iter().map(hex::encode).collect();
        for nf_hex in &pre_nf_hex {
            self.state.claimed_nullifiers.insert(nf_hex.clone());
        }
        // Keep outgoing token tracking in sync if the user redeemed one of their own bearer tokens.
        for tok in &mut self.state.outgoing_tokens {
            if tok.status == OutgoingTokenStatus::Unclaimed
                && !tok.nullifiers_hex.is_empty()
                && tok.nullifiers_hex.iter().all(|nf| pre_nf_hex.contains(nf))
            {
                tok.status = if activity_kind == EcashTxKind::Reclaim {
                    OutgoingTokenStatus::Reclaimed
                } else {
                    OutgoingTokenStatus::Claimed
                };
            }
        }
        self.state.prune_outgoing_tokens();

        let note = self.insert_unspent_note_if_absent(
            fed_id,
            out_tree_id,
            new_leaf,
            effective_out,
            BEARER_LOCK_HASH,
            *derived.secret,
            Some(rx_counter),
            rx_path,
            rx_root,
        );
        let completed_at = self.clock.now_secs();
        self.state.completed_receives.insert(
            pending_rx_key,
            CompletedReceiveEntry {
                note_id: note.id.clone(),
                amount_grains: effective_out,
                completed_at,
            },
        );
        self.state.prune_completed_receives();

        let memo = if activity_kind == EcashTxKind::Reclaim {
            let orig = decoded_tokens[0].memo.trim();
            if orig.is_empty() {
                "Reclaimed outgoing eCash".to_string()
            } else {
                format!("Reclaimed: {orig}")
            }
        } else if decoded_tokens.len() == 1 {
            decoded_tokens[0].memo.clone()
        } else {
            format!("Batched claim ({} tokens)", decoded_tokens.len())
        };
        let id_prefix = if activity_kind == EcashTxKind::Reclaim {
            "reclaim"
        } else {
            "rx"
        };
        self.state.push_tx_history_dedup(EcashTxRecord {
            id: format!("{id_prefix}:{request_id}"),
            kind: activity_kind,
            fed_id_hex: fed_key,
            amount_grains: effective_out,
            fee_grains: effective_fee,
            timestamp: completed_at,
            memo,
            reference: Some(request_id),
            counterparty_pubkey: None,
        });
        self.save().await?;
        Ok((note, swap_resp))
    }

    // -----------------------------------------------------------------------
    // Melting (eCash -> Scruple L1 Address via `POST /v1/melt/xsl`)
    // -----------------------------------------------------------------------

    /// Melt eCash notes directly to a Bech32m Scruple L1 address (`xsl1p...` / `xsl1z...`),
    /// defaulting to SIP-0002 Path A (clean un-spend of original inputs on refund).
    pub async fn melt_to_l1(
        &mut self,
        fed_id: &Hash32,
        target_address: &str,
        amount_grains: u64,
        speed: MeltSpeed,
    ) -> ScrupleResult<MeltSubmission> {
        self.melt_to_l1_with_mode(fed_id, target_address, amount_grains, speed, false)
            .await
    }

    /// Melt eCash notes to a Bech32m Scruple L1 address with explicit Path A (`use_refund_note = false`)
    /// or Path B (`use_refund_note = true`) refund semantics.
    pub async fn melt_to_l1_with_mode(
        &mut self,
        fed_id: &Hash32,
        target_address: &str,
        amount_grains: u64,
        speed: MeltSpeed,
        use_refund_note: bool,
    ) -> ScrupleResult<MeltSubmission> {
        let (addr_ver, addr_hash) = parse_bech32m_for_network(target_address, self.state.network)?;
        if amount_grains < DUST_FLOOR {
            return Err(ScrupleError::DustOutput {
                amount: amount_grains,
                dust_floor: DUST_FLOOR,
            });
        }
        let _ = self.sync_note_states(fed_id).await;
        let (info, synced_root) = self.sync_federation(fed_id).await?;
        let fed_rec = self.federation_rec(fed_id)?.clone();

        let quote: MeltQuote = self
            .post_json_failover(
                &fed_rec.guardian_urls,
                fed_rec.cors_proxy_url.as_deref(),
                "/v1/melt/quote/xsl",
                &MeltQuoteRequest {
                    address: target_address.to_string(),
                    amount_grains,
                    speed,
                },
                false,
            )
            .await?;

        if quote.amount_grains != amount_grains || quote.address != target_address {
            return Err(ScrupleError::InvalidResponse(
                "melt quote parameters do not match request".into(),
            ));
        }
        // Cap gateway-quoted L1 fee reserve so a malicious federation cannot drain
        // the wallet via an absurd `fee_reserve_grains` value (max(50k grains, 20% of amount), capped at 5M grains / 0.05 XSL).
        const MAX_MELT_FEE_RESERVE_CEILING: u64 = 5_000_000;
        let max_allowed_reserve = (amount_grains / 5).clamp(50_000, MAX_MELT_FEE_RESERVE_CEILING);
        if quote.fee_reserve_grains > max_allowed_reserve {
            return Err(ScrupleError::InvalidResponse(format!(
                "melt quote fee_reserve_grains ({}) exceeds safety ceiling ({max_allowed_reserve})",
                quote.fee_reserve_grains
            )));
        }

        let melt_amount = quote
            .amount_grains
            .checked_add(quote.fee_reserve_grains)
            .ok_or_else(|| ScrupleError::InvalidArgument("melt_amount overflow".into()))?;
        let _ = self.consolidate_notes_until(fed_id, melt_amount).await;
        let selected = self.select_unspent_notes(fed_id, melt_amount)?;
        let in_tree_id = selected[0].tree_id;
        let out_tree_id = info.trees.active_tree_id;
        let total_in: u64 = selected.iter().map(|n| n.amount).sum();
        let change_grains = total_in - melt_amount;

        let mut input_note_ids = Vec::with_capacity(selected.len());
        let mut input_nullifiers = Vec::with_capacity(selected.len());
        for n in &selected {
            input_note_ids.push(n.id.clone());
            input_nullifiers.push(n.nullifier()?);
        }

        let mut out_commitments = Vec::new();
        let mut recovery_hints = Vec::new();
        let mut pending_change_notes = Vec::new();
        if change_grains > 0 {
            let cc = self.state.counters.allocate_next(fed_id, out_tree_id)?;
            let derived = self.derive_hd_output(fed_id, out_tree_id, cc, change_grains)?;
            out_commitments.push(derived.commitment);
            recovery_hints.push(derived.recovery_hint);
            pending_change_notes.push(PendingOutputNote {
                fed_id: *fed_id,
                tree_id: out_tree_id,
                amount: change_grains,
                lock_hash: BEARER_LOCK_HASH,
                secret: *derived.secret,
                hd_counter: cc,
            });
        }

        // Default to SIP-0002 Path A (clean un-spend of original inputs on refund);
        // allocate a Path-B refund note only when explicitly requested.
        let (refund_note_id, refund_lock_hash, refund_recovery_hint, pending_refund_note) =
            if use_refund_note {
                let rf_counter = self.state.counters.allocate_next(fed_id, out_tree_id)?;
                let rf_derived = self.derive_hd_output(fed_id, out_tree_id, rf_counter, melt_amount)?;
                (
                    Some(rf_derived.note_id),
                    Some(BEARER_LOCK_HASH),
                    Some(rf_derived.recovery_hint),
                    Some(PendingOutputNote {
                        fed_id: *fed_id,
                        tree_id: out_tree_id,
                        amount: melt_amount,
                        lock_hash: BEARER_LOCK_HASH,
                        secret: *rf_derived.secret,
                        hd_counter: rf_counter,
                    }),
                )
            } else {
                (None, None, None, None)
            };

        let request_id = random_request_id("melt");
        let bind_digest = compute_melt_bind_digest_with_refund(
            &request_id,
            &quote.quote_id,
            addr_ver,
            &addr_hash,
            quote.amount_grains,
            &refund_note_id.unwrap_or([0u8; 32]),
            &refund_lock_hash.unwrap_or(BEARER_LOCK_HASH),
            &recovery_hints,
            refund_recovery_hint.as_ref(),
        );

        self.set_notes_state(
            &input_note_ids,
            EcashNoteState::PendingMelt {
                quote_id: quote.quote_id.clone(),
            },
        );
        self.state.pending_melts.insert(
            quote.quote_id.clone(),
            PendingMeltRecord {
                quote_id: quote.quote_id.clone(),
                request_id,
                fed_id: *fed_id,
                in_tree_id,
                out_tree_id,
                target_address: target_address.to_string(),
                amount_grains: quote.amount_grains,
                fee_reserve_grains: quote.fee_reserve_grains,
                input_note_ids,
                input_nullifiers,
                pending_change_notes,
                pending_refund_note,
                refund_note_id,
                refund_lock_hash,
                refund_recovery_hint,
                out_commitments,
                bind_digest,
                recovery_hints,
                submitted: false,
                state: MeltState::Unpaid,
                l1_txid: None,
                created_at: self.clock.now_secs(),
            },
        );
        self.save().await?;

        self.execute_pending_melt_inner(&quote.quote_id, Some(&synced_root))
            .await
    }

    pub async fn execute_pending_melt(&mut self, quote_id: &str) -> ScrupleResult<MeltSubmission> {
        self.execute_pending_melt_inner(quote_id, None).await
    }

    async fn execute_pending_melt_inner(
        &mut self,
        quote_id: &str,
        known_root: Option<&MerkleRootResponse>,
    ) -> ScrupleResult<MeltSubmission> {
        let rec = self
            .state
            .pending_melts
            .get(quote_id)
            .cloned()
            .ok_or_else(|| ScrupleError::InvalidArgument(format!("unknown pending melt {quote_id}")))?;
        let fed_id = rec.fed_id;
        let melt_amount = rec.amount_grains.saturating_add(rec.fee_reserve_grains);
        let selected = self.load_notes_by_ids(&rec.input_note_ids)?;
        let (input_dtos, nullifiers, in_lock_hashes, anchor_root) = self
            .prepare_input_witness_dtos(&fed_id, rec.in_tree_id, &selected, known_root)
            .await?;

        let output_dtos: Vec<StarkOutputWitnessDto> = rec
            .pending_change_notes
            .iter()
            .map(|c| StarkOutputWitnessDto {
                out_note_id_hex: hex::encode(compute_note_id(&c.secret)),
                out_amount: c.amount,
                out_lock_hash_hex: hex::encode(c.lock_hash),
            })
            .collect();
        let change_grains: u64 = rec.pending_change_notes.iter().map(|c| c.amount).sum();

        let prove_req = StarkProveRequest {
            federation_id_hex: hex::encode(fed_id),
            in_tree_id: rec.in_tree_id,
            out_tree_id: rec.out_tree_id,
            anchor_root_hex: hex::encode(anchor_root),
            nullifiers_hex: nullifiers.iter().map(hex::encode).collect(),
            out_commitments_hex: rec.out_commitments.iter().map(hex::encode).collect(),
            in_lock_hashes_hex: in_lock_hashes.iter().map(hex::encode).collect(),
            melt_amount,
            fee: 0,
            bind_digest_hex: hex::encode(rec.bind_digest),
            inputs: input_dtos,
            outputs: output_dtos,
        };
        let stark_proof_b64 = self.prover.prove_swap_melt(&prove_req).await?;

        let melt_req = MeltRequest {
            request_id: rec.request_id.clone(),
            quote_id: rec.quote_id.clone(),
            in_tree_id: rec.in_tree_id,
            out_tree_id: rec.out_tree_id,
            anchor_root,
            nullifiers,
            out_commitments: rec.out_commitments.clone(),
            in_lock_hashes,
            fee: 0,
            bind_digest: rec.bind_digest,
            stark_proof_b64,
            lock_witnesses: Vec::new(),
            refund_note_id: rec.refund_note_id,
            refund_lock_hash: rec.refund_lock_hash,
            recovery_hints: rec.recovery_hints.clone(),
            refund_recovery_hint: rec.refund_recovery_hint.clone(),
        };

        let fed_rec = self.federation_rec(&fed_id)?.clone();
        let resp: MeltResponse = self
            .post_json_failover(
                &fed_rec.guardian_urls,
                fed_rec.cors_proxy_url.as_deref(),
                "/v1/melt/xsl",
                &melt_req,
                false,
            )
            .await?;

        // Persist `submitted = true` IMMEDIATELY after `POST /v1/melt/xsl` succeeds and
        // BEFORE any follow-up `GET /v1/melt/quote/xsl/{id}` so transient GET failures
        // never cause duplicate re-proving or re-submission on recovery.
        if let Some(m) = self.state.pending_melts.get_mut(quote_id) {
            m.submitted = true;
            m.state = resp.state;
            m.l1_txid = resp.l1_txid;
        }
        self.state.push_tx_history_dedup(EcashTxRecord {
            id: format!("melt:{}", rec.quote_id),
            kind: EcashTxKind::MeltWithdraw,
            fed_id_hex: hex::encode(fed_id),
            amount_grains: rec.amount_grains,
            fee_grains: rec.fee_reserve_grains,
            timestamp: self.clock.now_secs(),
            memo: format!("Withdraw to {}", rec.target_address),
            reference: resp.l1_txid.map(hex::encode).or(Some(rec.quote_id.clone())),
            counterparty_pubkey: None,
        });
        self.save().await?;

        let quote_path = format!("/v1/melt/quote/xsl/{}", rec.quote_id);
        let quote: MeltQuote = match self
            .get_json_failover(
                &fed_rec.guardian_urls,
                fed_rec.cors_proxy_url.as_deref(),
                &quote_path,
                false,
            )
            .await
        {
            Ok(q) => q,
            Err(_) => MeltQuote {
                quote_id: rec.quote_id.clone(),
                address: rec.target_address.clone(),
                amount_grains: rec.amount_grains,
                fee_reserve_grains: rec.fee_reserve_grains,
                speed: MeltSpeed::Batched,
                state: resp.state,
                expiry_unix: rec.created_at.saturating_add(3600),
                l1_txid: resp.l1_txid,
                change_leaf_indices: resp.change_leaf_indices.clone(),
                refund_leaf_index: None,
                confirmations: 0,
                required_confirmations: 0,
                guardian_sigs: Vec::new(),
            },
        };

        Ok(MeltSubmission {
            quote,
            response: resp,
            melt_amount_grains: melt_amount,
            fee_reserve_grains: rec.fee_reserve_grains,
            change_grains,
        })
    }

    /// Poll a submitted melt quote and finalize change/refund notes on terminal state.
    pub async fn poll_melt(&mut self, fed_id: &Hash32, quote_id: &str) -> ScrupleResult<MeltQuote> {
        let fed_rec = self.federation_rec(fed_id)?.clone();
        let path = format!("/v1/melt/quote/xsl/{quote_id}");
        let quote: MeltQuote = if fed_rec.info.custody.guardians_total > 1
            && fed_rec.guardian_urls.len() > 1
        {
            // Multi-guardian BFT melt poll: require `>= M` agreement on terminal states
            // (`Confirmed`, `Refunded`, `Expired`) so one Byzantine guardian cannot spoof
            // settlement or prematurely un-spend/drop a melt.
            let results = self
                .get_json_fanout::<MeltQuote>(
                    &fed_rec.guardian_urls,
                    fed_rec.cors_proxy_url.as_deref(),
                    &path,
                    false,
                )
                .await;
            let mut valid: Vec<MeltQuote> = Vec::new();
            let mut last_err: Option<ScrupleError> = None;
            for (_u, r) in results {
                match r {
                    Ok(q) if q.quote_id == quote_id => valid.push(q),
                    Ok(_) => {
                        last_err = Some(ScrupleError::InvalidResponse(
                            "melt poll returned mismatched quote_id".into(),
                        ));
                    }
                    Err(e) => last_err = Some(e),
                }
            }
            if valid.is_empty() {
                return Err(last_err.unwrap_or_else(|| {
                    ScrupleError::Transport("no guardian returned melt quote status".into())
                }));
            }
            let threshold = fed_rec.info.custody.threshold as usize;
            let terminal_quorum = [MeltState::Confirmed, MeltState::Refunded, MeltState::Expired]
                .into_iter()
                .find_map(|st| {
                    let matching: Vec<&MeltQuote> = valid.iter().filter(|q| q.state == st).collect();
                    if matching.len() >= threshold {
                        Some((*matching[0]).clone())
                    } else {
                        None
                    }
                });
            if let Some(q) = terminal_quorum {
                q
            } else {
                // Non-terminal or below terminal quorum: return a non-terminal view conservatively.
                let mut best = valid
                    .iter()
                    .find(|q| {
                        !matches!(
                            q.state,
                            MeltState::Confirmed | MeltState::Refunded | MeltState::Expired
                        )
                    })
                    .cloned()
                    .unwrap_or_else(|| valid[0].clone());
                if matches!(
                    best.state,
                    MeltState::Confirmed | MeltState::Refunded | MeltState::Expired
                ) {
                    best.state = MeltState::Pending;
                }
                best
            }
        } else {
            self.get_json_failover(
                &fed_rec.guardian_urls,
                fed_rec.cors_proxy_url.as_deref(),
                &path,
                false,
            )
            .await?
        };
        let Some(rec) = self.state.pending_melts.get(quote_id).cloned() else {
            return Ok(quote);
        };

        match quote.state {
            MeltState::Confirmed => {
                // Verify and import EVERY change note BEFORE marking inputs Spent or
                // removing `pending_melts`. Propagating `?` guarantees transient network
                // errors keep the pending melt record intact for the next poll/recovery.
                if rec.pending_change_notes.len() > quote.change_leaf_indices.len() {
                    return Err(ScrupleError::InvalidResponse(format!(
                        "confirmed melt quote returned {} change leaf indices for {} expected change notes",
                        quote.change_leaf_indices.len(),
                        rec.pending_change_notes.len()
                    )));
                }
                let mut verified_change = Vec::with_capacity(rec.pending_change_notes.len());
                for (pending_note, &leaf_idx) in rec
                    .pending_change_notes
                    .iter()
                    .zip(quote.change_leaf_indices.iter())
                {
                    let cm = compute_commitment(
                        fed_id,
                        pending_note.tree_id,
                        pending_note.amount,
                        &pending_note.lock_hash,
                        &compute_note_id(&pending_note.secret),
                    )?;
                    let (p, r) = self
                        .fetch_verified_subtree_path(fed_id, pending_note.tree_id, leaf_idx, &cm, None)
                        .await?;
                    verified_change.push((pending_note, leaf_idx, p, r));
                }
                for (pending_note, leaf_idx, p, r) in verified_change {
                    let _ = self.insert_unspent_note_if_absent(
                        *fed_id,
                        pending_note.tree_id,
                        leaf_idx,
                        pending_note.amount,
                        pending_note.lock_hash,
                        pending_note.secret,
                        Some(pending_note.hd_counter),
                        p,
                        r,
                    );
                }
                self.set_notes_state(&rec.input_note_ids, EcashNoteState::Spent);
                self.state.pending_melts.remove(quote_id);
                self.save().await?;
            }
            MeltState::Refunded => {
                if let Some(rf) = &rec.pending_refund_note {
                    // Path B refund: verify & import BOTH `pending_refund_note` AND every
                    // note in `pending_change_notes` BEFORE marking original inputs Spent!
                    let leaf_idx = quote.refund_leaf_index.ok_or_else(|| {
                        ScrupleError::InvalidResponse(
                            "refunded melt quote missing refund_leaf_index".into(),
                        )
                    })?;
                    if rec.pending_change_notes.len() > quote.change_leaf_indices.len() {
                        return Err(ScrupleError::InvalidResponse(format!(
                            "refunded Path-B melt returned {} change leaf indices for {} expected change notes",
                            quote.change_leaf_indices.len(),
                            rec.pending_change_notes.len()
                        )));
                    }
                    let rf_cm = compute_commitment(
                        fed_id,
                        rf.tree_id,
                        rf.amount,
                        &rf.lock_hash,
                        &compute_note_id(&rf.secret),
                    )?;
                    let (rf_path, rf_root) = self
                        .fetch_verified_subtree_path(fed_id, rf.tree_id, leaf_idx, &rf_cm, None)
                        .await?;

                    let mut verified_change = Vec::with_capacity(rec.pending_change_notes.len());
                    for (pending_note, &change_leaf_idx) in rec
                        .pending_change_notes
                        .iter()
                        .zip(quote.change_leaf_indices.iter())
                    {
                        let cm = compute_commitment(
                            fed_id,
                            pending_note.tree_id,
                            pending_note.amount,
                            &pending_note.lock_hash,
                            &compute_note_id(&pending_note.secret),
                        )?;
                        let (p, r) = self
                            .fetch_verified_subtree_path(
                                fed_id,
                                pending_note.tree_id,
                                change_leaf_idx,
                                &cm,
                                None,
                            )
                            .await?;
                        verified_change.push((pending_note, change_leaf_idx, p, r));
                    }

                    let _ = self.insert_unspent_note_if_absent(
                        *fed_id,
                        rf.tree_id,
                        leaf_idx,
                        rf.amount,
                        rf.lock_hash,
                        rf.secret,
                        Some(rf.hd_counter),
                        rf_path,
                        rf_root,
                    );
                    for (pending_note, change_leaf_idx, p, r) in verified_change {
                        let _ = self.insert_unspent_note_if_absent(
                            *fed_id,
                            pending_note.tree_id,
                            change_leaf_idx,
                            pending_note.amount,
                            pending_note.lock_hash,
                            pending_note.secret,
                            Some(pending_note.hd_counter),
                            p,
                            r,
                        );
                    }
                    self.set_notes_state(&rec.input_note_ids, EcashNoteState::Spent);
                } else {
                    // Path A rollback: inputs remain unspent.
                    self.set_notes_state(&rec.input_note_ids, EcashNoteState::Unspent);
                }
                self.state.pending_melts.remove(quote_id);
                self.save().await?;
            }
            MeltState::Expired => {
                self.set_notes_state(&rec.input_note_ids, EcashNoteState::Unspent);
                self.state.pending_melts.remove(quote_id);
                self.save().await?;
            }
            _ => {
                if let Some(m) = self.state.pending_melts.get_mut(quote_id) {
                    m.state = quote.state;
                    m.l1_txid = quote.l1_txid;
                }
                self.save().await?;
            }
        }
        Ok(quote)
    }

    // -----------------------------------------------------------------------
    // Crash Recovery, Privacy Restore, and Retired-Tree Migration
    // -----------------------------------------------------------------------

    /// Remove a pending mint quote from local tracking (used when explicitly dismissing
    /// an unfunded quote or abandoning an orphaned deposit after user confirmation).
    pub async fn dismiss_pending_mint_quote(&mut self, quote_id: &str) -> ScrupleResult<bool> {
        let removed = self.state.pending_mint_quotes.remove(quote_id).is_some();
        if removed {
            self.save().await?;
        }
        Ok(removed)
    }

    /// Resume and reconcile all pending sends, mints, receives, and melts.
    pub async fn recover_pending(&mut self) -> ScrupleResult<RecoverySummary> {
        let mut summary = RecoverySummary::default();
        let now_secs = self.clock.now_secs();

        let send_ids: Vec<String> = self.state.pending_sends.keys().cloned().collect();
        for req_id in send_ids {
            match self.resume_pending_send(&req_id).await {
                Ok(res) => summary.recovered_sends.push(res),
                Err(e) => {
                    // On 400/409/4002 conflicts, verify via `/v1/checkstate` whether all inputs
                    // remain Unspent; if so, cleanly roll back so notes are never stranded.
                    if matches!(
                        &e,
                        ScrupleError::Api { status: 400 | 409, .. }
                            | ScrupleError::Api { code: 4002, .. }
                    ) && let Some(rec) = self.state.pending_sends.get(&req_id).cloned()
                        && let Ok(states) = self
                            .checkstate_padded(&rec.fed_id, rec.in_tree_id, &rec.input_nullifiers)
                            .await
                        && !states.is_empty()
                        && states.iter().all(|st| matches!(st, NullifierState::Unspent))
                    {
                        self.set_notes_state(&rec.input_note_ids, EcashNoteState::Unspent);
                        self.state.pending_sends.remove(&req_id);
                        continue;
                    }
                    summary.errors.push(format!("send {req_id}: {e}"));
                }
            }
        }

        let mint_ids: Vec<(Hash32, String)> = self
            .state
            .pending_mint_quotes
            .values()
            .map(|pq| (pq.fed_id, pq.quote.quote_id.clone()))
            .collect();
        for (fed_id, qid) in mint_ids {
            let had_allocated_counter = self
                .state
                .pending_mint_quotes
                .get(&qid)
                .and_then(|pq| pq.allocated_counter)
                .is_some();
            match self.poll_mint_quote(&fed_id, &qid).await {
                Ok(q) if q.state == MintQuoteState::Paid => {
                    match self.claim_mint_quote(&fed_id, &qid).await {
                        Ok(_) => summary.recovered_mints.push(qid),
                        Err(e) => summary.errors.push(format!("mint {qid}: {e}")),
                    }
                }
                Ok(q) if q.state == MintQuoteState::Issued => {
                    // Crash between `POST /v1/mint/xsl` and local save: replay idempotent claim
                    // using persisted `allocated_counter` to recover the issued note!
                    if had_allocated_counter {
                        match self.claim_mint_quote(&fed_id, &qid).await {
                            Ok(_) => summary.recovered_mints.push(qid),
                            Err(e) => summary.errors.push(format!("mint reissue {qid}: {e}")),
                        }
                    } else {
                        self.state.pending_mint_quotes.remove(&qid);
                    }
                }
                Ok(q) if q.state == MintQuoteState::Expired => {
                    // Retain expired quotes throughout the 30-day `monitor_until_unix` late-deposit
                    // monitoring window; only drop once the window has genuinely elapsed.
                    if q.monitor_until_unix == 0 || now_secs > q.monitor_until_unix {
                        self.state.pending_mint_quotes.remove(&qid);
                    }
                }
                Ok(q) if q.state == MintQuoteState::DoubleSpendDetected => {
                    self.state.pending_mint_quotes.remove(&qid);
                }
                Ok(_) => {}
                Err(e) => summary.errors.push(format!("mint poll {qid}: {e}")),
            }
        }

        let rx_items: Vec<(String, String)> = self
            .state
            .pending_receives
            .iter()
            .filter(|(_, r)| !r.token_str.is_empty())
            .map(|(k, r)| (k.clone(), r.token_str.clone()))
            .collect();
        for (key, tok) in rx_items {
            match self.receive_token(&tok).await {
                Ok((note, _)) => summary.recovered_receives.push(note.id),
                Err(e) => summary.errors.push(format!("receive {key}: {e}")),
            }
        }

        let melt_items: Vec<(Hash32, String, bool)> = self
            .state
            .pending_melts
            .values()
            .map(|m| (m.fed_id, m.quote_id.clone(), m.submitted))
            .collect();
        for (fed_id, qid, submitted) in melt_items {
            if !submitted
                && let Err(e) = self.execute_pending_melt(&qid).await
            {
                if matches!(
                    &e,
                    ScrupleError::Api { status: 400 | 409, .. }
                        | ScrupleError::Api { code: 4002, .. }
                ) && let Some(rec) = self.state.pending_melts.get(&qid).cloned()
                    && let Ok(states) = self
                        .checkstate_padded(&rec.fed_id, rec.in_tree_id, &rec.input_nullifiers)
                        .await
                    && !states.is_empty()
                    && states.iter().all(|st| matches!(st, NullifierState::Unspent))
                {
                    self.set_notes_state(&rec.input_note_ids, EcashNoteState::Unspent);
                    self.state.pending_melts.remove(&qid);
                    continue;
                }
                summary.errors.push(format!("melt submit {qid}: {e}"));
                continue;
            }
            match self.poll_melt(&fed_id, &qid).await {
                Ok(q)
                    if matches!(
                        q.state,
                        MeltState::Confirmed | MeltState::Refunded | MeltState::Expired
                    ) =>
                {
                    summary.recovered_melts.push(qid);
                }
                Ok(_) => {}
                Err(e) => summary.errors.push(format!("melt poll {qid}: {e}")),
            }
        }
        let _ = self.save().await;
        Ok(summary)
    }

    /// Privacy-preserving BIP-39 restore across a joined federation using padded
    /// multiples-of-64 `/v1/restore` batches + multiples-of-32 `/v1/checkstate`,
    /// strictly advancing monotonic HD counters (`max + 1 + 16`).
    pub async fn restore_federation(
        &mut self,
        fed_id: &Hash32,
        gap_limit: u32,
    ) -> ScrupleResult<RestoreSummary> {
        let gap = gap_limit.max(1);
        let (info, _root) = self.sync_federation(fed_id).await?;
        let fed_rec = self.federation_rec(fed_id)?.clone();

        let mut tree_ids: Vec<u32> = info.trees.retired_trees.iter().map(|t| t.tree_id).collect();
        if !tree_ids.contains(&info.trees.active_tree_id) {
            tree_ids.push(info.trees.active_tree_id);
        }
        tree_ids.sort_unstable();

        let existing_positions: BTreeSet<(u32, u32)> = self
            .state
            .notes
            .iter()
            .filter(|n| n.fed_id == *fed_id)
            .map(|n| (n.tree_id, n.leaf_index))
            .collect();

        let fed_key = hex::encode(fed_id);
        let mut total_hints_found = 0usize;
        let mut unspent_notes_restored = 0usize;
        let mut restored_balance_grains = 0u64;
        let mut next_counters = BTreeMap::new();
        let mut overall_max_discovered: Option<u32> = None;

        for &tree_id in &tree_ids {
            let mut next_scan = 0u32;
            let mut consecutive_misses = 0u32;
            let mut max_discovered: Option<u32> = None;
            let mut seen_candidates: BTreeSet<(u32, u32)> = BTreeSet::new();
            let mut candidates: Vec<(u32, Hash32, u32, u64, Hash32, Hash32)> = Vec::new();

            while consecutive_misses < gap {
                let window = 64u32.min(gap.saturating_sub(consecutive_misses).max(1));
                let mut tag_to_counter: BTreeMap<HintTag, (u32, Hash32)> = BTreeMap::new();
                let mut real_tags = Vec::with_capacity(window as usize);
                for offset in 0..window {
                    let c = next_scan.saturating_add(offset);
                    let secret = derive_note_secret(&self.master_seed, fed_id, tree_id, c);
                    let tag = derive_hint_tag(&secret);
                    tag_to_counter.insert(tag, (c, *secret));
                    real_tags.push(tag);
                }

                let padded_tags = build_padded_restore_batch(&real_tags);
                let restore_req = RestoreRequest {
                    hint_tags: padded_tags,
                };
                // Multi-guardian BFT restore: union hints across `>= N - M + 1` guardians
                // so up to `f = N - M` Byzantine guardians cannot censor recovery hints.
                let all_hints = if fed_rec.info.custody.guardians_total > 1
                    && fed_rec.guardian_urls.len() > 1
                {
                    let results = self
                        .post_json_fanout::<_, RestoreResponse>(
                            &fed_rec.guardian_urls,
                            fed_rec.cors_proxy_url.as_deref(),
                            "/v1/restore",
                            &restore_req,
                            true,
                        )
                        .await?;
                    let min_honest = usize::from(
                        fed_rec
                            .info
                            .custody
                            .guardians_total
                            .saturating_sub(fed_rec.info.custody.threshold)
                            .saturating_add(1),
                    )
                    .min(fed_rec.guardian_urls.len())
                    .max(1);
                    let mut ok_count = 0usize;
                    let mut last_err: Option<ScrupleError> = None;
                    let mut unioned = Vec::new();
                    for (_u, r) in results {
                        match r {
                            Ok(resp) => {
                                ok_count += 1;
                                unioned.extend(resp.hints);
                            }
                            Err(e) => last_err = Some(e),
                        }
                    }
                    if ok_count < min_honest {
                        return Err(last_err.unwrap_or_else(|| {
                            ScrupleError::InvalidAttestation(format!(
                                "/v1/restore received {ok_count} valid responses < required {min_honest}"
                            ))
                        }));
                    }
                    unioned
                } else {
                    let resp: RestoreResponse = self
                        .post_json_failover(
                            &fed_rec.guardian_urls,
                            fed_rec.cors_proxy_url.as_deref(),
                            "/v1/restore",
                            &restore_req,
                            true,
                        )
                        .await?;
                    resp.hints
                };

                let mut matched = BTreeSet::new();
                for entry in all_hints {
                    if entry.tree_id != tree_id {
                        continue;
                    }
                    if let Some(&(counter, secret)) = tag_to_counter.get(&entry.tag)
                        && let Ok(pt) = decrypt_recovery_hint(&secret, &entry.ciphertext)
                        && seen_candidates.insert((counter, entry.leaf_index))
                    {
                        let note_id = compute_note_id(&secret);
                        if let Ok(cm) =
                            compute_commitment(fed_id, tree_id, pt.amount, &pt.lock_hash, &note_id)
                        {
                            let nf = compute_nullifier(fed_id, tree_id, &cm, &secret);
                            matched.insert(counter);
                            max_discovered = Some(max_discovered.map_or(counter, |m| m.max(counter)));
                            total_hints_found += 1;
                            candidates.push((
                                counter,
                                secret,
                                entry.leaf_index,
                                pt.amount,
                                pt.lock_hash,
                                nf,
                            ));
                        }
                    }
                }

                for offset in 0..window {
                    if matched.contains(&next_scan.saturating_add(offset)) {
                        consecutive_misses = 0;
                    } else {
                        consecutive_misses += 1;
                    }
                }
                next_scan = next_scan.saturating_add(window);
            }

            if let Some(max_c) = max_discovered {
                overall_max_discovered =
                    Some(overall_max_discovered.map_or(max_c, |m| m.max(max_c)));
                let nc = self.state.counters.record_restored_max(
                    fed_id,
                    tree_id,
                    max_c,
                    MonotonicCounterTracker::RESTORE_SAFETY_MARGIN,
                )?;
                next_counters.insert(tree_id, nc);
            } else {
                next_counters.insert(tree_id, self.state.counters.peek(fed_id, tree_id));
            }

            if !candidates.is_empty() {
                let nfs: Vec<Hash32> = candidates.iter().map(|c| c.5).collect();
                let states = self.checkstate_padded(fed_id, tree_id, &nfs).await?;
                // Fetch ONE verified Merkle root per tree so every restored note in the same
                // 1,024-leaf bucket hits the bounded subtree cache cleanly.
                let tree_root = self
                    .fetch_verified_root(
                        &info,
                        &fed_rec.guardian_urls,
                        fed_rec.cors_proxy_url.as_deref(),
                        tree_id,
                        Some(fed_rec.last_attested_epoch_id),
                        Some(fed_rec.last_attested_epoch_timestamp),
                    )
                    .await
                    .ok();
                let now_secs = self.clock.now_secs();
                for ((counter, secret, leaf_index, amount, lock_hash, _), st) in
                    candidates.into_iter().zip(states)
                {
                    if !matches!(st, NullifierState::Unspent)
                        || existing_positions.contains(&(tree_id, leaf_index))
                    {
                        continue;
                    }
                    let cm = compute_commitment(
                        fed_id,
                        tree_id,
                        amount,
                        &lock_hash,
                        &compute_note_id(&secret),
                    )?;
                    if let Ok((path, root)) = self
                        .fetch_verified_subtree_path(
                            fed_id,
                            tree_id,
                            leaf_index,
                            &cm,
                            tree_root.as_ref(),
                        )
                        .await
                    {
                        let _ = self.insert_unspent_note_if_absent(
                            *fed_id,
                            tree_id,
                            leaf_index,
                            amount,
                            lock_hash,
                            secret,
                            Some(counter),
                            path,
                            root,
                        );
                        self.state.push_tx_history_dedup(EcashTxRecord {
                            id: format!("restore:{fed_key}:{tree_id}:{leaf_index}"),
                            kind: EcashTxKind::Restored,
                            fed_id_hex: fed_key.clone(),
                            amount_grains: amount,
                            fee_grains: 0,
                            timestamp: now_secs,
                            memo: format!("Restored from 24-word key (tree {tree_id})"),
                            reference: Some(format!("{tree_id}:{leaf_index}")),
                            counterparty_pubkey: None,
                        });
                        unspent_notes_restored += 1;
                        restored_balance_grains = restored_balance_grains.saturating_add(amount);
                    }
                }
            }
        }

        // Advance `mint_claim_counters` beyond the highest recovered counter + safety margin
        // so future L1 deposit quotes never reuse a pre-restore SQIsign claim key index.
        if let Some(max_c) = overall_max_discovered {
            let safe_next = max_c
                .saturating_add(1)
                .saturating_add(MonotonicCounterTracker::RESTORE_SAFETY_MARGIN);
            let entry = self
                .state
                .mint_claim_counters
                .entry(fed_key.clone())
                .or_insert(0);
            if *entry < safe_next {
                *entry = safe_next;
            }
        }

        self.save().await?;
        Ok(RestoreSummary {
            federation_id: fed_key,
            trees_scanned: tree_ids,
            total_hints_found,
            unspent_notes_restored,
            restored_balance_grains,
            next_counters,
        })
    }

    /// Estimate the maximum amount sendable on `fed_id`, accounting for the 4-input STARK
    /// limit and any multi-step consolidation fees required to combine fragmented notes.
    pub fn max_sendable_quote(&self, fed_id: &Hash32) -> MaxAmountQuote {
        let Ok(rec) = self.federation_rec(fed_id) else {
            return MaxAmountQuote::default();
        };
        let swap_fee = rec.info.fees.swap_fee_grains;
        let (total, steps) = self.plan_consolidation_overhead(fed_id, rec.info.trees.active_tree_id);
        let total_fee = swap_fee.saturating_mul((steps as u64).saturating_add(1));
        if total <= total_fee {
            return MaxAmountQuote {
                max_grains: 0,
                estimated_fee_grains: total_fee,
                requires_consolidation: steps > 0,
                consolidation_steps: steps,
            };
        }
        MaxAmountQuote {
            max_grains: total - total_fee,
            estimated_fee_grains: total_fee,
            requires_consolidation: steps > 0,
            consolidation_steps: steps,
        }
    }

    /// Estimate the maximum amount withdrawable (melted) to Scruple L1 on `fed_id`,
    /// accounting for consolidation swaps, federation `min_melt_fee_reserve_grains`, and limits.
    pub fn max_withdrawable_quote(&self, fed_id: &Hash32, _speed: MeltSpeed) -> MaxAmountQuote {
        let Ok(rec) = self.federation_rec(fed_id) else {
            return MaxAmountQuote::default();
        };
        let swap_fee = rec.info.fees.swap_fee_grains;
        let melt_reserve = rec.info.fees.min_melt_fee_reserve_grains;
        let (total, steps) = self.plan_consolidation_overhead(fed_id, rec.info.trees.active_tree_id);
        let consolidation_fees = swap_fee.saturating_mul(steps as u64);
        let total_fee = consolidation_fees.saturating_add(melt_reserve);
        let min_melt = rec.info.limits.min_melt_grains.max(DUST_FLOOR);
        let raw_max = total.saturating_sub(total_fee);
        let capped_max = if rec.info.limits.max_melt_grains > 0 {
            raw_max.min(rec.info.limits.max_melt_grains)
        } else {
            raw_max
        };
        if capped_max < min_melt {
            return MaxAmountQuote {
                max_grains: 0,
                estimated_fee_grains: total_fee,
                requires_consolidation: steps > 0,
                consolidation_steps: steps,
            };
        }
        MaxAmountQuote {
            max_grains: capped_max,
            estimated_fee_grains: total_fee,
            requires_consolidation: steps > 0,
            consolidation_steps: steps,
        }
    }

    fn plan_consolidation_overhead(&self, fed_id: &Hash32, active_tree: u32) -> (u64, usize) {
        let mut by_tree: BTreeMap<u32, (usize, u64)> = BTreeMap::new();
        for n in &self.state.notes {
            if n.fed_id == *fed_id
                && n.state == EcashNoteState::Unspent
                && n.lock_hash == BEARER_LOCK_HASH
            {
                let entry = by_tree.entry(n.tree_id).or_insert((0, 0));
                entry.0 += 1;
                entry.1 = entry.1.saturating_add(n.amount);
            }
        }
        if by_tree.is_empty() {
            return (0, 0);
        }
        // Single-tree case (most common): no cross-tree migration needed.
        if by_tree.len() == 1 {
            let &(count, total) = by_tree.values().next().unwrap();
            let steps = if count <= MAX_SWAP_INPUTS {
                0
            } else {
                (count - MAX_SWAP_INPUTS).div_ceil(MAX_SWAP_INPUTS - 1)
            };
            return (total, steps);
        }
        // Multi-tree case: retired trees merge into `active_tree` in chunks of 4, then reduce active_tree to <= 4.
        let mut total = 0u64;
        let mut steps = 0usize;
        let mut active_count = 0usize;
        for (tid, (count, sum)) in by_tree {
            total = total.saturating_add(sum);
            if tid == active_tree {
                active_count += count;
            } else {
                let chunks = count.div_ceil(MAX_SWAP_INPUTS);
                steps += chunks;
                active_count += chunks;
            }
        }
        if active_count > MAX_SWAP_INPUTS {
            steps += (active_count - MAX_SWAP_INPUTS).div_ceil(MAX_SWAP_INPUTS - 1);
        }
        (total, steps)
    }

    /// Consolidate fragmented unspent bearer notes on `fed_id` in 4-to-1 batches onto
    /// the active tree until at most 1 unspent note remains. Returns number of consolidation swaps.
    pub async fn consolidate_notes(&mut self, fed_id: &Hash32) -> ScrupleResult<usize> {
        let mut swaps = 0usize;
        for _ in 0..20 {
            if !self.consolidate_one_chunk(fed_id).await? {
                break;
            }
            swaps += 1;
        }
        Ok(swaps)
    }

    /// Automatically consolidate fragmented notes in 4-to-1 batches only as much as needed
    /// for `select_unspent_notes(fed_id, target_needed)` to succeed.
    async fn consolidate_notes_until(
        &mut self,
        fed_id: &Hash32,
        target_needed: u64,
    ) -> ScrupleResult<usize> {
        let mut swaps = 0usize;
        for _ in 0..12 {
            if self.select_unspent_notes(fed_id, target_needed).is_ok() {
                break;
            }
            let swap_fee = self
                .federation_rec(fed_id)
                .map(|r| r.info.fees.swap_fee_grains)
                .unwrap_or(0);
            if self.balance_for_federation(fed_id) < target_needed.saturating_add(swap_fee) {
                break;
            }
            if !self.consolidate_one_chunk(fed_id).await? {
                break;
            }
            swaps += 1;
        }
        Ok(swaps)
    }

    async fn consolidate_one_chunk(&mut self, fed_id: &Hash32) -> ScrupleResult<bool> {
        let (info, _root) = self.sync_federation(fed_id).await?;
        let active_tree = info.trees.active_tree_id;
        let swap_fee = info.fees.swap_fee_grains;

        let mut by_tree: BTreeMap<u32, Vec<EcashNote>> = BTreeMap::new();
        for n in &self.state.notes {
            if n.fed_id == *fed_id
                && n.state == EcashNoteState::Unspent
                && n.lock_hash == BEARER_LOCK_HASH
            {
                by_tree.entry(n.tree_id).or_default().push(n.clone());
            }
        }

        // Prefer retired trees first (even 1 note if > swap_fee), else active tree when >= 2 notes.
        let chosen: Option<(u32, Vec<EcashNote>)> = by_tree
            .iter()
            .filter(|&(&tid, notes)| tid != active_tree && !notes.is_empty())
            .map(|(&tid, notes)| (tid, notes.clone()))
            .next()
            .or_else(|| {
                by_tree
                    .get(&active_tree)
                    .filter(|notes| notes.len() >= 2)
                    .map(|notes| (active_tree, notes.clone()))
            });

        let Some((in_tree_id, mut notes)) = chosen else {
            return Ok(false);
        };
        // Pick the 4 largest notes so each consolidation step maximizes immediate spendable capacity.
        notes.sort_by_key(|n| std::cmp::Reverse(n.amount));
        let chunk: Vec<EcashNote> = notes.into_iter().take(MAX_SWAP_INPUTS).collect();
        let total_in: u64 = chunk.iter().map(|n| n.amount).sum();
        if total_in <= swap_fee {
            return Ok(false);
        }
        let out_amount = total_in - swap_fee;
        let cc = self.state.counters.allocate_next(fed_id, active_tree)?;
        let derived = self.derive_hd_output(fed_id, active_tree, cc, out_amount)?;
        let hints = vec![derived.recovery_hint];
        let req_id = random_request_id("consolidate");
        let bind_digest = compute_swap_bind_digest(&req_id, &hints);
        let out_commitments = vec![derived.commitment];
        let ids: Vec<String> = chunk.iter().map(|n| n.id.clone()).collect();
        let mut input_nullifiers = Vec::with_capacity(chunk.len());
        for n in &chunk {
            input_nullifiers.push(n.nullifier()?);
        }
        let gateway_url = self
            .federation_rec(fed_id)?
            .guardian_urls
            .first()
            .cloned()
            .unwrap_or_default();

        let pending = PendingSendRecord {
            request_id: req_id.clone(),
            fed_id: *fed_id,
            suite_id: info.suite_id,
            gateway_url,
            in_tree_id,
            out_tree_id: active_tree,
            input_note_ids: ids.clone(),
            input_nullifiers,
            change_counter: Some(cc),
            change_amount: out_amount,
            recipient_secret: [0u8; 32],
            recipient_amount: 0,
            recipient_lock_desc: None,
            out_commitments,
            bind_digest,
            recovery_hints: hints,
            fee_grains: swap_fee,
            memo: format!("Consolidated {} notes", chunk.len()),
            is_migration: in_tree_id != active_tree,
            is_consolidation: true,
        };
        self.set_notes_state(
            &ids,
            EcashNoteState::PendingSend {
                request_id: req_id.clone(),
            },
        );
        self.state.pending_sends.insert(req_id.clone(), pending);
        self.save().await?;

        self.resume_pending_send_inner(&req_id, None, EcashTxKind::Consolidation)
            .await?;
        Ok(true)
    }

    /// Migrate any unspent notes sitting on retired commitment trees onto the active tree.
    pub async fn migrate_retired_notes(&mut self, fed_id: &Hash32) -> ScrupleResult<usize> {
        let (info, _root) = self.sync_federation(fed_id).await?;
        let active_tree = info.trees.active_tree_id;
        let swap_fee = info.fees.swap_fee_grains;

        let mut retired_by_tree: BTreeMap<u32, Vec<EcashNote>> = BTreeMap::new();
        for n in &self.state.notes {
            if n.fed_id == *fed_id
                && n.state == EcashNoteState::Unspent
                && n.tree_id != active_tree
                && n.lock_hash == BEARER_LOCK_HASH
            {
                retired_by_tree.entry(n.tree_id).or_default().push(n.clone());
            }
        }

        let mut migrated = 0usize;
        for (in_tree_id, notes) in retired_by_tree {
            for chunk in notes.chunks(MAX_SWAP_INPUTS) {
                let total_in: u64 = chunk.iter().map(|n| n.amount).sum();
                if total_in <= swap_fee {
                    continue;
                }
                let out_amount = total_in - swap_fee;
                let cc = self.state.counters.allocate_next(fed_id, active_tree)?;
                let derived = self.derive_hd_output(fed_id, active_tree, cc, out_amount)?;
                let hints = vec![derived.recovery_hint];
                let req_id = random_request_id("migrate");
                let bind_digest = compute_swap_bind_digest(&req_id, &hints);
                let out_commitments = vec![derived.commitment];
                let ids: Vec<String> = chunk.iter().map(|n| n.id.clone()).collect();
                let mut input_nullifiers = Vec::with_capacity(chunk.len());
                for n in chunk {
                    input_nullifiers.push(n.nullifier()?);
                }
                let gateway_url = self
                    .federation_rec(fed_id)?
                    .guardian_urls
                    .first()
                    .cloned()
                    .unwrap_or_default();

                // Write-ahead persist BOTH `PendingSendRecord` AND `PendingSend` note markers
                // BEFORE STARK proving or calling `/v1/swap` so any crash or network error
                // recovers cleanly via `recover_pending()` without freezing notes!
                let pending = PendingSendRecord {
                    request_id: req_id.clone(),
                    fed_id: *fed_id,
                    suite_id: info.suite_id,
                    gateway_url,
                    in_tree_id,
                    out_tree_id: active_tree,
                    input_note_ids: ids.clone(),
                    input_nullifiers,
                    change_counter: Some(cc),
                    change_amount: out_amount,
                    recipient_secret: [0u8; 32],
                    recipient_amount: 0,
                    recipient_lock_desc: None,
                    out_commitments,
                    bind_digest,
                    recovery_hints: hints,
                    fee_grains: swap_fee,
                    memo: format!("Migrated tree {in_tree_id} -> {active_tree}"),
                    is_migration: true,
                    is_consolidation: false,
                };
                self.set_notes_state(
                    &ids,
                    EcashNoteState::PendingSend {
                        request_id: req_id.clone(),
                    },
                );
                self.state.pending_sends.insert(req_id.clone(), pending);
                self.save().await?;

                self.resume_pending_send_inner(&req_id, None, EcashTxKind::TreeMigration)
                    .await?;
                migrated += chunk.len();
            }
        }
        Ok(migrated)
    }

    // -----------------------------------------------------------------------
    // Internal Helpers
    // -----------------------------------------------------------------------

    fn enforce_soft_cap(&self, fed_id: &Hash32, incoming_grains: u64) -> ScrupleResult<()> {
        let cap = self.federation_rec(fed_id)?.soft_balance_cap_grains;
        let current = self.balance_for_federation(fed_id);
        if current.saturating_add(incoming_grains) > cap {
            return Err(ScrupleError::SoftBalanceCapExceeded {
                current,
                incoming: incoming_grains,
                cap,
            });
        }
        Ok(())
    }

    fn derive_hd_output(
        &self,
        fed_id: &Hash32,
        tree_id: u32,
        counter: u32,
        amount: u64,
    ) -> ScrupleResult<DerivedHdOutput> {
        let secret = derive_note_secret(&self.master_seed, fed_id, tree_id, counter);
        let note_id = compute_note_id(&secret);
        let commitment = compute_commitment(fed_id, tree_id, amount, &BEARER_LOCK_HASH, &note_id)?;
        let recovery_hint = encrypt_recovery_hint(&secret, amount, &BEARER_LOCK_HASH)?;
        Ok(DerivedHdOutput {
            secret,
            note_id,
            commitment,
            recovery_hint,
        })
    }

    /// STARK-cliff-aware note selector:
    /// 1. Drains retired trees first so sunsetting notes migrate naturally without extra fees.
    /// 2. Prefers the smallest single note >= `needed` (1-input STARK).
    /// 3. Prefers the tightest 2-note pair >= `needed` (avoids the 2 -> 3 STARK trace doubling cliff).
    /// 4. Falls back to largest-first up to `MAX_SWAP_INPUTS` (4).
    fn select_unspent_notes(&self, fed_id: &Hash32, needed: u64) -> ScrupleResult<Vec<EcashNote>> {
        let active_tree = self
            .federation_rec(fed_id)
            .ok()
            .map(|r| r.info.trees.active_tree_id);
        let mut by_tree: BTreeMap<u32, Vec<EcashNote>> = BTreeMap::new();
        for n in &self.state.notes {
            if n.fed_id == *fed_id
                && n.state == EcashNoteState::Unspent
                && n.lock_hash == BEARER_LOCK_HASH
            {
                by_tree.entry(n.tree_id).or_default().push(n.clone());
            }
        }

        // Order trees: retired trees first, active tree last.
        let mut ordered_trees: Vec<(u32, Vec<EcashNote>)> = by_tree.into_iter().collect();
        ordered_trees.sort_by_key(|(tid, _)| (Some(*tid) == active_tree, *tid));

        let mut total_avail = 0u64;
        for (_, notes) in &ordered_trees {
            for n in notes {
                total_avail = total_avail.saturating_add(n.amount);
            }
        }

        for (_, mut notes) in ordered_trees {
            // 1. Smallest single note >= needed (exact match wins immediately).
            if let Some(best_single) = notes
                .iter()
                .filter(|n| n.amount >= needed)
                .min_by_key(|n| n.amount)
            {
                return Ok(vec![best_single.clone()]);
            }

            // 2. Tightest 2-note pair >= needed (stays below the 2 -> 3 STARK trace doubling cliff).
            let mut best_pair: Option<(u64, usize, usize)> = None;
            for i in 0..notes.len() {
                for j in (i + 1)..notes.len() {
                    let sum = notes[i].amount.saturating_add(notes[j].amount);
                    if sum >= needed {
                        let excess = sum - needed;
                        if best_pair.is_none_or(|(best_excess, _, _)| excess < best_excess) {
                            best_pair = Some((excess, i, j));
                        }
                    }
                }
            }
            if let Some((_, i, j)) = best_pair {
                return Ok(vec![notes[i].clone(), notes[j].clone()]);
            }

            // 3. Largest-first up to MAX_SWAP_INPUTS (4).
            notes.sort_by_key(|n| std::cmp::Reverse(n.amount));
            let mut acc = 0u64;
            let mut picked = Vec::new();
            for n in notes.iter().take(MAX_SWAP_INPUTS) {
                picked.push(n.clone());
                acc = acc.saturating_add(n.amount);
                if acc >= needed {
                    return Ok(picked);
                }
            }
        }

        Err(ScrupleError::InsufficientFunds {
            available: total_avail,
            required: needed,
        })
    }

    fn load_notes_by_ids(&self, ids: &[String]) -> ScrupleResult<Vec<EcashNote>> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let note = self
                .state
                .notes
                .iter()
                .find(|n| &n.id == id)
                .cloned()
                .ok_or_else(|| ScrupleError::Storage(format!("missing note {id}")))?;
            out.push(note);
        }
        Ok(out)
    }

    fn set_notes_state(&mut self, ids: &[String], state: EcashNoteState) {
        for n in &mut self.state.notes {
            if ids.contains(&n.id) {
                n.state = state.clone();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_unspent_note_if_absent(
        &mut self,
        fed_id: Hash32,
        tree_id: u32,
        leaf_index: u32,
        amount: u64,
        lock_hash: Hash32,
        secret: Hash32,
        hd_counter: Option<u32>,
        cached_path: MerklePath,
        cached_anchor_root: Hash32,
    ) -> EcashNote {
        if let Some(existing) = self
            .state
            .notes
            .iter()
            .find(|n| n.fed_id == fed_id && n.tree_id == tree_id && n.leaf_index == leaf_index)
            .cloned()
        {
            return existing;
        }
        let id = self.state.allocate_local_id("note");
        let note = EcashNote {
            id,
            fed_id,
            tree_id,
            leaf_index,
            amount,
            lock_hash,
            lock_desc: None,
            secret,
            hd_counter,
            state: EcashNoteState::Unspent,
            cached_path: Some(cached_path),
            cached_anchor_root: Some(cached_anchor_root),
        };
        self.state.notes.push(note.clone());
        note
    }

    async fn fetch_verified_subtree_path(
        &mut self,
        fed_id: &Hash32,
        tree_id: u32,
        leaf_index: u32,
        expected_cm: &Hash32,
        known_root: Option<&MerkleRootResponse>,
    ) -> ScrupleResult<(MerklePath, Hash32)> {
        let fed_key = hex::encode(fed_id);
        let rec = self.federation_rec(fed_id)?.clone();
        let bucket_index = leaf_index / SUBTREE_BUCKET_SIZE;
        let sub_key = FederationRecord::subtree_key(tree_id, bucket_index);
        let mut last_err = None;

        for attempt in 0..SUBTREE_SYNC_MAX_ATTEMPTS {
            let mut root_resp = match known_root {
                Some(kr) if attempt == 0 && kr.tree_id == tree_id => kr.clone(),
                _ => {
                    let path = format!("/v1/merkle/root/{tree_id}");
                    let r: MerkleRootResponse = self
                        .get_json_failover(&rec.guardian_urls, rec.cors_proxy_url.as_deref(), &path, false)
                        .await?;
                    verify_merkle_root_response(
                        &rec.info,
                        &r,
                        Some(rec.last_attested_epoch_id),
                        Some(rec.last_attested_epoch_timestamp),
                    )?;
                    r
                }
            };

            let cached = self
                .state
                .federations
                .get(&fed_key)
                .and_then(|f| f.cached_subtrees.get(&sub_key))
                .filter(|s| {
                    s.anchor_root == root_resp.anchor_root
                        && s.bucket_height == SUBTREE_BUCKET_HEIGHT
                })
                .cloned();

            let (subtree, from_cache) = match cached {
                Some(s) => (s, true),
                None => {
                    let path = format!("/v1/merkle/subtree/{tree_id}/{bucket_index}");
                    let fresh: MerkleSubtreeResponse = self
                        .get_json_failover(&rec.guardian_urls, rec.cors_proxy_url.as_deref(), &path, true)
                        .await?;
                    if fresh.anchor_root != root_resp.anchor_root {
                        let rpath = format!("/v1/merkle/root/{tree_id}");
                        let r: MerkleRootResponse = self
                            .get_json_failover(
                                &rec.guardian_urls,
                                rec.cors_proxy_url.as_deref(),
                                &rpath,
                                false,
                            )
                            .await?;
                        verify_merkle_root_response(
                            &rec.info,
                            &r,
                            Some(rec.last_attested_epoch_id),
                            Some(rec.last_attested_epoch_timestamp),
                        )?;
                        root_resp = r;
                    }
                    (fresh, false)
                }
            };

            match verify_and_extract_subtree_path(
                &rec.info,
                &subtree,
                &root_resp,
                leaf_index,
                expected_cm,
                Some(rec.last_attested_epoch_id),
                Some(rec.last_attested_epoch_timestamp),
            ) {
                Ok(path) => {
                    self.record_attested_epoch(fed_id, root_resp.epoch_id, root_resp.epoch_timestamp);
                    if !from_cache
                        && subtree.anchor_root == root_resp.anchor_root
                        && subtree.bucket_height == SUBTREE_BUCKET_HEIGHT
                    {
                        self.cache_subtree_bounded(&fed_key, sub_key, subtree.clone());
                    }
                    return Ok((path, subtree.anchor_root));
                }
                Err(err @ ScrupleError::InvalidSubtree(_)) => {
                    if from_cache
                        && let Some(f) = self.state.federations.get_mut(&fed_key)
                    {
                        f.cached_subtrees.remove(&sub_key);
                    }
                    last_err = Some(err);
                }
                Err(err) => return Err(err),
            }
        }
        Err(last_err.unwrap_or_else(|| {
            ScrupleError::InvalidSubtree("failed to synchronize matching Merkle subtree".into())
        }))
    }

    fn record_attested_epoch(&mut self, fed_id: &Hash32, epoch_id: u64, epoch_timestamp: u64) {
        let fed_key = hex::encode(fed_id);
        if let Some(f) = self.state.federations.get_mut(&fed_key) {
            if epoch_id > f.last_attested_epoch_id {
                f.last_attested_epoch_id = epoch_id;
            }
            if epoch_timestamp > f.last_attested_epoch_timestamp {
                f.last_attested_epoch_timestamp = epoch_timestamp;
            }
        }
    }

    fn cache_subtree_bounded(
        &mut self,
        fed_key: &str,
        sub_key: String,
        subtree: MerkleSubtreeResponse,
    ) {
        const MAX_CACHED_SUBTREES_PER_FED: usize = 16;
        if let Some(f) = self.state.federations.get_mut(fed_key) {
            if f.cached_subtrees.len() >= MAX_CACHED_SUBTREES_PER_FED
                && !f.cached_subtrees.contains_key(&sub_key)
                && let Some(oldest_key) = f.cached_subtrees.keys().next().cloned()
            {
                f.cached_subtrees.remove(&oldest_key);
            }
            f.cached_subtrees.insert(sub_key, subtree);
        }
    }

    async fn prepare_input_witness_dtos(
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

    async fn prepare_input_witnesses_for_specs(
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
                    let path = format!("/v1/merkle/root/{in_tree_id}");
                    let r: MerkleRootResponse = self
                        .get_json_failover(
                            &rec.guardian_urls,
                            rec.cors_proxy_url.as_deref(),
                            &path,
                            false,
                        )
                        .await?;
                    verify_merkle_root_response(&rec.info, &r, min_epoch_id, min_epoch_ts)?;
                    r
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
                let rpath = format!("/v1/merkle/root/{in_tree_id}");
                let fresh_root: MerkleRootResponse = self
                    .get_json_failover(
                        &rec.guardian_urls,
                        rec.cors_proxy_url.as_deref(),
                        &rpath,
                        false,
                    )
                    .await?;
                verify_merkle_root_response(
                    &rec.info,
                    &fresh_root,
                    min_epoch_id,
                    min_epoch_ts,
                )?;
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

struct InputWitnessSpec {
    secret: Hash32,
    amount: u64,
    leaf_index: u32,
    lock_hash: Hash32,
}

fn normalize_guardian_url_for(raw: &str, allow_loopback: bool) -> Option<String> {
    canonicalize_guardian_url(raw, true, allow_loopback)
}

/// Resolve and deduplicate canonical guardian URLs from `FederationInfo`, enforcing
/// `urls.len() <= guardians_total` (preventing URL-alias inflation) and `>= threshold`
/// when `guardians_total > 1`.
fn resolve_guardian_urls(
    info: &FederationInfo,
    bootstrap: &[String],
    allow_loopback: bool,
) -> ScrupleResult<Vec<String>> {
    let max_guardians = info.custody.guardians_total as usize;
    let mut advertised: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    for g in &info.custody.guardians {
        if let Some(norm) = normalize_guardian_url_for(&g.url, allow_loopback)
            && seen.insert(norm.clone())
        {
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

fn random_request_id(prefix: &str) -> String {
    let mut bytes = [0u8; 8];
    OsRng.fill_bytes(&mut bytes);
    format!("{prefix}_{}", hex::encode(bytes))
}

fn is_failover_error(err: &ScrupleError) -> bool {
    match err {
        ScrupleError::Transport(_) => true,
        ScrupleError::Api { status, .. } => *status >= 500 || *status == 429,
        _ => false,
    }
}

fn decode_gateway_response<T: DeserializeOwned>(resp: HttpResponse) -> ScrupleResult<T> {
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

fn build_padded_checkstate_batch(real_nullifiers: &[Hash32]) -> (Vec<Hash32>, Vec<usize>) {
    let target_len = real_nullifiers
        .len()
        .max(CHECKSTATE_PADDING_MULTIPLE)
        .div_ceil(CHECKSTATE_PADDING_MULTIPLE)
        * CHECKSTATE_PADDING_MULTIPLE;
    let mut tagged: Vec<(Option<usize>, Hash32)> = Vec::with_capacity(target_len);
    for (i, &nf) in real_nullifiers.iter().enumerate() {
        tagged.push((Some(i), nf));
    }
    while tagged.len() < target_len {
        let mut decoy = [0u8; 32];
        OsRng.fill_bytes(&mut decoy);
        tagged.push((None, decoy));
    }
    tagged.shuffle(&mut OsRng);
    let mut real_positions = vec![0usize; real_nullifiers.len()];
    let mut padded = Vec::with_capacity(target_len);
    for (pos, (idx_opt, nf)) in tagged.into_iter().enumerate() {
        if let Some(i) = idx_opt {
            real_positions[i] = pos;
        }
        padded.push(nf);
    }
    (padded, real_positions)
}

fn build_padded_restore_batch(real_tags: &[HintTag]) -> Vec<HintTag> {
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
mod tests {
    use super::*;
    use crate::traits::{HttpResponse, ScrupleClock, ScrupleStorage, ScrupleTransport, TransportError};
    use async_trait::async_trait;
    use fips204::ml_dsa_65;
    use fips204::traits::SerDes;
    use scruple_cash_core::{
        compute_federation_id, CustodyConfig, CustodyMode, FeePolicy, GuardianDescriptor, L1Policy,
        MintLimits, TreesInfo,
    };
    use std::sync::Mutex;

    const GOLDEN_24W: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";

    #[derive(Default)]
    struct MemStorage(Mutex<BTreeMap<String, Vec<u8>>>);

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

    struct FixedClock(u64);
    impl ScrupleClock for FixedClock {
        fn now_secs(&self) -> u64 {
            self.0
        }
    }

    struct DummyProver;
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
}
