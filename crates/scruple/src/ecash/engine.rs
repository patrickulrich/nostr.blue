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
    CustodyMode, FederationInfo, Hash32, HintTag, LockAuthorization, LockDescriptor, LockWitness,
    MeltQuote, MeltQuoteRequest, MeltRequest, MeltResponse, MeltSpeed, MeltState, MerklePath,
    MerkleRootResponse, MerkleSubtreeResponse, MintOutputSpec, MintQuote, MintQuoteRequest,
    MintQuoteState, MintRequest, MintResponse, MonotonicCounterTracker, Network, NullifierState,
    P2pkLock, P2pkWitness, RecoveryHintEnvelope, RestoreRequest, RestoreResponse, SwapRequest,
    SwapResponse, TokenV1, ADDR_VERSION_MULTISIG_SQISIGN_L1, BEARER_LOCK_HASH, DUST_FLOOR,
    MAX_CHECKSTATE_BATCH, MAX_SWAP_INPUTS, PK_LEN, SUITE_PQ_STARK_BLAKE3, TOKEN_VERSION_V1,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::crypto_envelope::{open_json, seal_json};
use crate::ecash::attest::{
    verify_and_extract_subtree_path, verify_federation_info, verify_merkle_root_response,
    verify_mint_quote_sigs, verify_mint_response, verify_swap_response,
};
use crate::ecash::state::{
    EcashNote, EcashNoteState, EcashTxKind, EcashTxRecord, EcashWalletState, FederationRecord,
    PendingMeltRecord, PendingMintQuoteRecord, PendingOutputNote, PendingReceiveRecord,
    PendingSendRecord,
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

#[derive(Debug, Deserialize)]
struct GatewayErrorBody {
    code: u32,
    detail: String,
}

/// Summary of wallet balances for one joined federation.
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
        let (user_lock_pk, user_lock_sk) =
            derive_multisig_keypair(&master_seed, USER_LOCK_SQISIGN_ACCOUNT, 0);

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

    /// Join a SIP-0002 federation from one or more bootstrap guardian URLs,
    /// validating `3M > 2N` BFT quorum safety, `federation_id`, network match,
    /// and ML-DSA-65 active Merkle root attestation.
    pub async fn join_federation(
        &mut self,
        bootstrap_urls: &[String],
        cors_proxy_url: Option<String>,
    ) -> ScrupleResult<FederationInfo> {
        let cleaned_bootstrap: Vec<String> = bootstrap_urls
            .iter()
            .filter_map(|u| normalize_guardian_url(u))
            .collect();
        if cleaned_bootstrap.is_empty() {
            return Err(ScrupleError::InvalidArgument(
                "at least one valid guardian URL is required".into(),
            ));
        }
        let proxy_clean = cors_proxy_url
            .map(|p| p.trim().trim_end_matches('/').to_string())
            .filter(|p| !p.is_empty());

        let mut info: FederationInfo = self
            .get_json_failover(&cleaned_bootstrap, proxy_clean.as_deref(), "/v1/info", false)
            .await?;
        if info.network != self.state.network {
            return Err(ScrupleError::NetworkMismatch {
                expected: self.state.network.to_string(),
                actual: info.network.to_string(),
            });
        }
        verify_federation_info(&info)?;

        // Resolve guardian URLs without allowing URL-alias duplication past N.
        let max_guardians = info.custody.guardians_total as usize;
        let mut advertised: Vec<String> = Vec::new();
        let mut seen = BTreeSet::new();
        for g in &info.custody.guardians {
            if let Some(norm) = normalize_guardian_url(&g.url)
                && seen.insert(norm.clone())
            {
                advertised.push(norm);
            }
        }
        let urls = if max_guardians <= 1 {
            cleaned_bootstrap.into_iter().take(1).collect()
        } else if advertised.len() == max_guardians {
            advertised
        } else {
            let mut merged = Vec::new();
            let mut mseen = BTreeSet::new();
            for u in cleaned_bootstrap.into_iter().chain(advertised) {
                if mseen.insert(u.clone()) {
                    merged.push(u);
                }
            }
            merged
        };

        let root_path = format!("/v1/merkle/root/{}", info.trees.active_tree_id);
        let root_resp: MerkleRootResponse = self
            .get_json_failover(&urls, proxy_clean.as_deref(), &root_path, false)
            .await?;
        verify_merkle_root_response(&info, &root_resp, None, None)?;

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

    /// Refresh `/v1/info` and ML-DSA-65 attested active Merkle root for `fed_id`.
    pub async fn sync_federation(
        &mut self,
        fed_id: &Hash32,
    ) -> ScrupleResult<(FederationInfo, MerkleRootResponse)> {
        let rec = self.federation_rec(fed_id)?.clone();
        let mut info: FederationInfo = self
            .get_json_failover(
                &rec.guardian_urls,
                rec.cors_proxy_url.as_deref(),
                "/v1/info",
                false,
            )
            .await?;
        if info.network != self.state.network {
            return Err(ScrupleError::NetworkMismatch {
                expected: self.state.network.to_string(),
                actual: info.network.to_string(),
            });
        }
        if info.federation_id != *fed_id {
            return Err(ScrupleError::InvalidFederation(
                "gateway returned mismatched federation_id".into(),
            ));
        }
        verify_federation_info(&info)?;

        let root_path = format!("/v1/merkle/root/{}", info.trees.active_tree_id);
        let root_resp: MerkleRootResponse = self
            .get_json_failover(
                &rec.guardian_urls,
                rec.cors_proxy_url.as_deref(),
                &root_path,
                false,
            )
            .await?;
        verify_merkle_root_response(
            &info,
            &root_resp,
            Some(rec.last_attested_epoch_id),
            Some(rec.last_attested_epoch_timestamp),
        )?;

        info.epoch_id = root_resp.epoch_id;
        info.epoch_timestamp = root_resp.epoch_timestamp;

        let target = self.federation_rec_mut(fed_id)?;
        target.info = info.clone();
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
        if marked_spent > 0 {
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
            let resp: CheckStateResponse = self
                .post_json_failover(
                    &rec.guardian_urls,
                    rec.cors_proxy_url.as_deref(),
                    "/v1/checkstate",
                    &CheckStateRequest {
                        tree_id,
                        nullifiers: padded,
                    },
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
        let tx_id = self.state.allocate_local_id("mint");
        self.state.push_tx_history(EcashTxRecord {
            id: tx_id,
            kind: EcashTxKind::MintDeposit,
            fed_id_hex: hex::encode(fed_id),
            amount_grains: credited,
            fee_grains: 0,
            timestamp: self.clock.now_secs(),
            memo: format!("Deposit quote {quote_id}"),
            reference: Some(quote_id.to_string()),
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

        let selected = self.select_unspent_notes(fed_id, needed)?;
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
        output_dtos.push(StarkOutputWitnessDto {
            out_note_id_hex: hex::encode(recip_note_id),
            out_amount: rec.recipient_amount,
            out_lock_hash_hex: hex::encode(recip_lock_hash),
        });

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
        let tx_id = self.state.allocate_local_id("send");
        self.state.push_tx_history(EcashTxRecord {
            id: tx_id,
            kind: tx_kind,
            fed_id_hex: hex::encode(fed_id),
            amount_grains: rec.recipient_amount,
            fee_grains: rec.fee_grains,
            timestamp: self.clock.now_secs(),
            memo: rec.memo.clone(),
            reference: Some(rec.request_id.clone()),
        });
        self.save().await?;

        let token = TokenV1 {
            version: TOKEN_VERSION_V1,
            suite_id: rec.suite_id,
            fed_id,
            gateway_url: rec.gateway_url,
            memo: rec.memo,
            notes: vec![CompactNote {
                tree_id: rec.out_tree_id,
                leaf_index: recip_leaf,
                amount: rec.recipient_amount,
                secret: rec.recipient_secret,
                lock_desc: rec.recipient_lock_desc,
            }],
        }
        .encode_string()?;

        Ok(SendResult {
            token,
            amount_grains: rec.recipient_amount,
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
    /// Deduplicates already-claimed nullifiers via `claimed_nullifiers` (Appendix F).
    pub async fn receive_token(&mut self, raw_token: &str) -> ScrupleResult<(EcashNote, SwapResponse)> {
        let stripped = strip_token_uri_prefix(raw_token);
        let token = TokenV1::decode_string(stripped)?;
        if token.suite_id != SUITE_PQ_STARK_BLAKE3 {
            return Err(ScrupleError::InvalidArgument(format!(
                "unsupported token suite_id 0x{:02x}",
                token.suite_id
            )));
        }
        if token.notes.is_empty() || token.notes.len() > MAX_SWAP_INPUTS {
            return Err(ScrupleError::InvalidArgument(format!(
                "token note count {} outside 1..={MAX_SWAP_INPUTS}",
                token.notes.len()
            )));
        }
        let fed_id = token.fed_id;
        let fed_key = hex::encode(fed_id);
        if !self.state.federations.contains_key(&fed_key) {
            return Err(ScrupleError::UnknownFederation(fed_key));
        }

        let in_tree_id = token.notes[0].tree_id;
        if token.notes.iter().any(|n| n.tree_id != in_tree_id) {
            return Err(ScrupleError::InvalidArgument(
                "all notes in a token must belong to one tree_id".into(),
            ));
        }

        let mut parsed_locks: Vec<(usize, LockDescriptor)> = Vec::new();
        let mut note_lock_hashes = Vec::with_capacity(token.notes.len());
        let mut pre_nullifiers = Vec::with_capacity(token.notes.len());
        let mut total_in = 0u64;

        for (idx, cn) in token.notes.iter().enumerate() {
            total_in = total_in
                .checked_add(cn.amount)
                .ok_or_else(|| ScrupleError::InvalidArgument("token amount overflow".into()))?;
            let lock_hash = match &cn.lock_desc {
                Some(raw) => {
                    let desc = LockDescriptor::from_bytes(raw)?;
                    match &desc {
                        LockDescriptor::P2pk(p) => {
                            if p.receiver_pk != self.user_lock_pk {
                                return Err(ScrupleError::Crypto(
                                    "P2PK token receiver_pk does not match this wallet's lock key"
                                        .into(),
                                ));
                            }
                        }
                        LockDescriptor::Htlc(_) => {
                            return Err(ScrupleError::InvalidArgument(
                                "HTLC-locked tokens require explicit preimage claim".into(),
                            ));
                        }
                    }
                    let lh = desc.lock_hash();
                    parsed_locks.push((idx, desc));
                    lh
                }
                None => BEARER_LOCK_HASH,
            };
            let note_id = compute_note_id(&cn.secret);
            let cm = compute_commitment(&fed_id, in_tree_id, cn.amount, &lock_hash, &note_id)?;
            let nf = compute_nullifier(&fed_id, in_tree_id, &cm, &cn.secret);
            note_lock_hashes.push(lock_hash);
            pre_nullifiers.push(nf);
        }

        if pre_nullifiers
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
        self.enforce_soft_cap(&fed_id, out_amount)?;

        // Fetch verified Merkle paths against a single anchor root.
        let mut input_dtos = Vec::with_capacity(token.notes.len());
        let mut anchor_root = synced_root.anchor_root;
        for (cn, &lock_hash) in token.notes.iter().zip(&note_lock_hashes) {
            let note_id = compute_note_id(&cn.secret);
            let cm = compute_commitment(&fed_id, in_tree_id, cn.amount, &lock_hash, &note_id)?;
            let (path, root) = self
                .fetch_verified_subtree_path(&fed_id, in_tree_id, cn.leaf_index, &cm, Some(&synced_root))
                .await?;
            anchor_root = root;
            input_dtos.push(StarkInputWitnessDto {
                secret_hex: hex::encode(cn.secret),
                amount: cn.amount,
                leaf_index: cn.leaf_index,
                merkle_path_hex: path.siblings.iter().map(hex::encode).collect(),
            });
        }

        let pending_rx_key = format!("{fed_key}:{in_tree_id}:{}", hex::encode(pre_nullifiers[0]));
        let (out_tree_id, rx_counter, request_id, effective_fee, effective_out, persisted_hints, persisted_bind) =
            if let Some(prev) = self.state.pending_receives.get(&pending_rx_key).cloned() {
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
                        token_str: stripped.to_string(),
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
            for (input_index, desc) in parsed_locks {
                let sig = sign_message(&self.user_lock_sk, &spend_digest)?;
                lock_witnesses.push(LockAuthorization {
                    input_index,
                    descriptor: desc,
                    witness: LockWitness::P2pk(P2pkWitness::Receiver { sig }),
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
        let swap_resp: SwapResponse = self
            .post_json_failover(
                &fed_rec.guardian_urls,
                fed_rec.cors_proxy_url.as_deref(),
                "/v1/swap",
                &swap_req,
                false,
            )
            .await?;

        let known_root = verify_swap_response(
            &info,
            &swap_resp,
            1,
            &request_id,
            out_tree_id,
            Some(fed_rec.last_attested_epoch_id),
            Some(fed_rec.last_attested_epoch_timestamp),
        )?;
        let new_leaf = *swap_resp
            .leaf_indices
            .first()
            .ok_or_else(|| ScrupleError::InvalidResponse("swap response missing leaf_index".into()))?;
        let (rx_path, rx_root) = self
            .fetch_verified_subtree_path(&fed_id, out_tree_id, new_leaf, &derived.commitment, Some(&known_root))
            .await?;

        self.state.pending_receives.remove(&pending_rx_key);
        for nf in &pre_nullifiers {
            self.state.claimed_nullifiers.insert(hex::encode(nf));
        }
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
        let tx_id = self.state.allocate_local_id("rx");
        self.state.push_tx_history(EcashTxRecord {
            id: tx_id,
            kind: EcashTxKind::Receive,
            fed_id_hex: fed_key,
            amount_grains: effective_out,
            fee_grains: effective_fee,
            timestamp: self.clock.now_secs(),
            memo: token.memo,
            reference: Some(request_id),
        });
        self.save().await?;
        Ok((note, swap_resp))
    }

    // -----------------------------------------------------------------------
    // Melting (eCash -> Scruple L1 Address via `POST /v1/melt/xsl`)
    // -----------------------------------------------------------------------

    /// Melt eCash notes directly to a Bech32m Scruple L1 address (`xsl1p...` / `xsl1z...`).
    pub async fn melt_to_l1(
        &mut self,
        fed_id: &Hash32,
        target_address: &str,
        amount_grains: u64,
        speed: MeltSpeed,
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

        // Always include Path-B refund note for safety across L1 fee spikes.
        let rf_counter = self.state.counters.allocate_next(fed_id, out_tree_id)?;
        let rf_derived = self.derive_hd_output(fed_id, out_tree_id, rf_counter, melt_amount)?;
        let refund_note_id = rf_derived.note_id;
        let refund_lock_hash = BEARER_LOCK_HASH;
        let refund_recovery_hint = Some(rf_derived.recovery_hint);
        let pending_refund_note = Some(PendingOutputNote {
            fed_id: *fed_id,
            tree_id: out_tree_id,
            amount: melt_amount,
            lock_hash: BEARER_LOCK_HASH,
            secret: *rf_derived.secret,
            hd_counter: rf_counter,
        });

        let request_id = random_request_id("melt");
        let bind_digest = compute_melt_bind_digest_with_refund(
            &request_id,
            &quote.quote_id,
            addr_ver,
            &addr_hash,
            quote.amount_grains,
            &refund_note_id,
            &refund_lock_hash,
            &recovery_hints,
            refund_recovery_hint.as_ref(),
        );
        let refund_note_id = Some(refund_note_id);
        let refund_lock_hash = Some(refund_lock_hash);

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

        let quote_path = format!("/v1/melt/quote/xsl/{}", rec.quote_id);
        let quote: MeltQuote = self
            .get_json_failover(
                &fed_rec.guardian_urls,
                fed_rec.cors_proxy_url.as_deref(),
                &quote_path,
                false,
            )
            .await?;

        if let Some(m) = self.state.pending_melts.get_mut(quote_id) {
            m.submitted = true;
            m.state = resp.state;
            m.l1_txid = resp.l1_txid;
        }
        let tx_id = self.state.allocate_local_id("melt");
        self.state.push_tx_history(EcashTxRecord {
            id: tx_id,
            kind: EcashTxKind::MeltWithdraw,
            fed_id_hex: hex::encode(fed_id),
            amount_grains: rec.amount_grains,
            fee_grains: rec.fee_reserve_grains,
            timestamp: self.clock.now_secs(),
            memo: format!("Withdraw to {}", rec.target_address),
            reference: resp.l1_txid.map(hex::encode).or(Some(rec.quote_id.clone())),
        });
        self.save().await?;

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
        let quote: MeltQuote = self
            .get_json_failover(&fed_rec.guardian_urls, fed_rec.cors_proxy_url.as_deref(), &path, false)
            .await?;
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
                    let leaf_idx = quote.refund_leaf_index.ok_or_else(|| {
                        ScrupleError::InvalidResponse(
                            "refunded melt quote missing refund_leaf_index".into(),
                        )
                    })?;
                    let cm = compute_commitment(
                        fed_id,
                        rf.tree_id,
                        rf.amount,
                        &rf.lock_hash,
                        &compute_note_id(&rf.secret),
                    )?;
                    let (p, r) = self
                        .fetch_verified_subtree_path(fed_id, rf.tree_id, leaf_idx, &cm, None)
                        .await?;
                    let _ = self.insert_unspent_note_if_absent(
                        *fed_id,
                        rf.tree_id,
                        leaf_idx,
                        rf.amount,
                        rf.lock_hash,
                        rf.secret,
                        Some(rf.hd_counter),
                        p,
                        r,
                    );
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

    /// Resume and reconcile all pending sends, mints, receives, and melts.
    pub async fn recover_pending(&mut self) -> ScrupleResult<RecoverySummary> {
        let mut summary = RecoverySummary::default();

        let send_ids: Vec<String> = self.state.pending_sends.keys().cloned().collect();
        for req_id in send_ids {
            match self.resume_pending_send(&req_id).await {
                Ok(res) => summary.recovered_sends.push(res),
                Err(e) => summary.errors.push(format!("send {req_id}: {e}")),
            }
        }

        let mint_ids: Vec<(Hash32, String)> = self
            .state
            .pending_mint_quotes
            .values()
            .map(|pq| (pq.fed_id, pq.quote.quote_id.clone()))
            .collect();
        for (fed_id, qid) in mint_ids {
            match self.poll_mint_quote(&fed_id, &qid).await {
                Ok(q) if q.state == MintQuoteState::Paid => match self.claim_mint_quote(&fed_id, &qid).await {
                    Ok(_) => summary.recovered_mints.push(qid),
                    Err(e) => summary.errors.push(format!("mint {qid}: {e}")),
                },
                Ok(q) if matches!(q.state, MintQuoteState::Expired | MintQuoteState::DoubleSpendDetected) => {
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
                summary.errors.push(format!("melt submit {qid}: {e}"));
                continue;
            }
            match self.poll_melt(&fed_id, &qid).await {
                Ok(q) if matches!(q.state, MeltState::Confirmed | MeltState::Refunded | MeltState::Expired) => {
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

        let mut total_hints_found = 0usize;
        let mut unspent_notes_restored = 0usize;
        let mut restored_balance_grains = 0u64;
        let mut next_counters = BTreeMap::new();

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
                let resp: RestoreResponse = self
                    .post_json_failover(
                        &fed_rec.guardian_urls,
                        fed_rec.cors_proxy_url.as_deref(),
                        "/v1/restore",
                        &RestoreRequest {
                            hint_tags: padded_tags,
                        },
                        true,
                    )
                    .await?;

                let mut matched = BTreeSet::new();
                for entry in resp.hints {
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
                        .fetch_verified_subtree_path(fed_id, tree_id, leaf_index, &cm, None)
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
                        unspent_notes_restored += 1;
                        restored_balance_grains = restored_balance_grains.saturating_add(amount);
                    }
                }
            }
        }

        self.save().await?;
        Ok(RestoreSummary {
            federation_id: hex::encode(fed_id),
            trees_scanned: tree_ids,
            total_hints_found,
            unspent_notes_restored,
            restored_balance_grains,
            next_counters,
        })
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
                let (input_dtos, nullifiers, in_lock_hashes, anchor_root) = self
                    .prepare_input_witness_dtos(fed_id, in_tree_id, chunk, None)
                    .await?;
                let cc = self.state.counters.allocate_next(fed_id, active_tree)?;
                let derived = self.derive_hd_output(fed_id, active_tree, cc, out_amount)?;
                let hints = vec![derived.recovery_hint];
                let req_id = random_request_id("migrate");
                let bind_digest = compute_swap_bind_digest(&req_id, &hints);
                let out_commitments = vec![derived.commitment];
                let ids: Vec<String> = chunk.iter().map(|n| n.id.clone()).collect();
                // Write-ahead persist the allocated counter and PendingSend marker BEFORE
                // submitting `/v1/swap` so a crash/failure mid-migration never reuses `cc`
                // or loses track of in-flight inputs.
                self.set_notes_state(
                    &ids,
                    EcashNoteState::PendingSend {
                        request_id: req_id.clone(),
                    },
                );
                self.save().await?;

                let prove_req = StarkProveRequest {
                    federation_id_hex: hex::encode(fed_id),
                    in_tree_id,
                    out_tree_id: active_tree,
                    anchor_root_hex: hex::encode(anchor_root),
                    nullifiers_hex: nullifiers.iter().map(hex::encode).collect(),
                    out_commitments_hex: out_commitments.iter().map(hex::encode).collect(),
                    in_lock_hashes_hex: in_lock_hashes.iter().map(hex::encode).collect(),
                    melt_amount: 0,
                    fee: swap_fee,
                    bind_digest_hex: hex::encode(bind_digest),
                    inputs: input_dtos,
                    outputs: vec![StarkOutputWitnessDto {
                        out_note_id_hex: hex::encode(derived.note_id),
                        out_amount,
                        out_lock_hash_hex: hex::encode(BEARER_LOCK_HASH),
                    }],
                };
                let stark_proof_b64 = self.prover.prove_swap_melt(&prove_req).await?;
                let swap_req = SwapRequest {
                    request_id: req_id.clone(),
                    in_tree_id,
                    out_tree_id: active_tree,
                    anchor_root,
                    nullifiers,
                    out_commitments,
                    in_lock_hashes,
                    fee: swap_fee,
                    bind_digest,
                    stark_proof_b64,
                    lock_witnesses: Vec::new(),
                    recovery_hints: hints,
                };
                let fed_rec = self.federation_rec(fed_id)?.clone();
                let resp: SwapResponse = self
                    .post_json_failover(
                        &fed_rec.guardian_urls,
                        fed_rec.cors_proxy_url.as_deref(),
                        "/v1/swap",
                        &swap_req,
                        false,
                    )
                    .await?;
                let known_root = verify_swap_response(
                    &info,
                    &resp,
                    1,
                    &req_id,
                    active_tree,
                    Some(fed_rec.last_attested_epoch_id),
                    Some(fed_rec.last_attested_epoch_timestamp),
                )?;
                let new_leaf = *resp
                    .leaf_indices
                    .first()
                    .ok_or_else(|| ScrupleError::InvalidResponse("missing migrated leaf".into()))?;
                let (path, root) = self
                    .fetch_verified_subtree_path(
                        fed_id,
                        active_tree,
                        new_leaf,
                        &derived.commitment,
                        Some(&known_root),
                    )
                    .await?;

                self.set_notes_state(&ids, EcashNoteState::Spent);
                let _ = self.insert_unspent_note_if_absent(
                    *fed_id,
                    active_tree,
                    new_leaf,
                    out_amount,
                    BEARER_LOCK_HASH,
                    *derived.secret,
                    Some(cc),
                    path,
                    root,
                );
                migrated += chunk.len();
                let tx_id = self.state.allocate_local_id("mig");
                self.state.push_tx_history(EcashTxRecord {
                    id: tx_id,
                    kind: EcashTxKind::TreeMigration,
                    fed_id_hex: hex::encode(fed_id),
                    amount_grains: out_amount,
                    fee_grains: swap_fee,
                    timestamp: self.clock.now_secs(),
                    memo: format!("Migrated tree {in_tree_id} -> {active_tree}"),
                    reference: Some(req_id),
                });
                // Commit every migrated chunk durably before moving to the next chunk.
                self.save().await?;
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

    fn select_unspent_notes(&self, fed_id: &Hash32, needed: u64) -> ScrupleResult<Vec<EcashNote>> {
        let mut by_tree: BTreeMap<u32, Vec<EcashNote>> = BTreeMap::new();
        for n in &self.state.notes {
            if n.fed_id == *fed_id
                && n.state == EcashNoteState::Unspent
                && n.lock_hash == BEARER_LOCK_HASH
            {
                by_tree.entry(n.tree_id).or_default().push(n.clone());
            }
        }
        let mut total_avail = 0u64;
        for notes in by_tree.values_mut() {
            notes.sort_by_key(|n| std::cmp::Reverse(n.amount));
            let tree_sum: u64 = notes.iter().map(|n| n.amount).sum();
            total_avail = total_avail.saturating_add(tree_sum);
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
                    if !from_cache
                        && subtree.anchor_root == root_resp.anchor_root
                        && subtree.bucket_height == SUBTREE_BUCKET_HEIGHT
                        && let Some(f) = self.state.federations.get_mut(&fed_key)
                    {
                        f.cached_subtrees.insert(sub_key, subtree.clone());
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

    async fn prepare_input_witness_dtos(
        &mut self,
        fed_id: &Hash32,
        in_tree_id: u32,
        notes: &[EcashNote],
        known_root: Option<&MerkleRootResponse>,
    ) -> ScrupleResult<(Vec<StarkInputWitnessDto>, Vec<Hash32>, Vec<Hash32>, Hash32)> {
        let mut root_resp = match known_root {
            Some(kr) if kr.tree_id == in_tree_id => kr.clone(),
            _ => {
                let rec = self.federation_rec(fed_id)?.clone();
                let path = format!("/v1/merkle/root/{in_tree_id}");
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

        let mut dtos = Vec::with_capacity(notes.len());
        let mut nullifiers = Vec::with_capacity(notes.len());
        let mut lock_hashes = Vec::with_capacity(notes.len());

        for n in notes {
            let cm = n.commitment()?;
            let nf = n.nullifier()?;
            let (path, root) = self
                .fetch_verified_subtree_path(fed_id, in_tree_id, n.leaf_index, &cm, Some(&root_resp))
                .await?;
            root_resp.anchor_root = root;
            nullifiers.push(nf);
            lock_hashes.push(n.lock_hash);
            dtos.push(StarkInputWitnessDto {
                secret_hex: hex::encode(n.secret),
                amount: n.amount,
                leaf_index: n.leaf_index,
                merkle_path_hex: path.siblings.iter().map(hex::encode).collect(),
            });
        }
        Ok((dtos, nullifiers, lock_hashes, root_resp.anchor_root))
    }
}

fn normalize_guardian_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.starts_with("https://") {
        Some(trimmed.to_string())
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        // Plaintext HTTP is permitted only for loopback development gateways or `.onion`.
        let authority = rest.split('/').next().unwrap_or("");
        let host = if authority.starts_with('[') {
            authority
                .split(']')
                .next()
                .map(|s| s.trim_start_matches('['))
                .unwrap_or("")
        } else {
            authority.split(':').next().unwrap_or("")
        };
        let host_lower = host.to_ascii_lowercase();
        if host_lower == "localhost"
            || host_lower == "127.0.0.1"
            || host_lower == "::1"
            || host_lower.ends_with(".onion")
        {
            Some(trimmed.to_string())
        } else {
            None
        }
    } else {
        None
    }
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
