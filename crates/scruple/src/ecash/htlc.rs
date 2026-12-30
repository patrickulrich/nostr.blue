//! Post-quantum cross-federation atomic HTLC swaps (`SIP-0002 §7.1`, `P2-3`).
//!
//! MIT-licensed port of `scruple-cash-wallet`'s HTLC invoice, note creation, claim (with all
//! 5 C8 preimage-reveal safety gates), refund, and cross-federation locktime safety margin.

use nostrblue_protocol::scruple_types::HtlcHashAlgorithm;
use rand::rngs::OsRng;
use rand::RngCore;
use scruple_cash_core::{
    compute_commitment, compute_htlc_digest, compute_htlc_sha256_digest, compute_note_id,
    compute_nullifier, validate_public_key_curve, Hash32, HtlcLock, HtlcSha256Lock, LockDescriptor,
    SwapResponse, TokenV1, LOCK_TAG_HTLC_SHA256, MAX_MEMO_LEN, PK_LEN,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::engine::{ReceiveLockMode, ScrupleEcashEngine, SendResult};
use super::state::{
    EcashNote, EcashTxKind, HtlcSecretRecord, OutgoingTokenRecord, OutgoingTokenStatus,
};
use super::token::strip_token_uri_prefix;
use crate::error::{ScrupleError, ScrupleResult};
use crate::traits::{ScrupleClock, ScrupleStorage, ScrupleTransport, StarkProverBackend};

/// Minimum required locktime safety margin (seconds) between Federation A's incoming HTLC expiry
/// and Federation B's outgoing HTLC expiry so a liquidity router always has ample time to claim
/// leg A after the receiver reveals the preimage on leg B.
pub const MIN_HTLC_LOCKTIME_MARGIN_SECS: u64 = 300;

/// Shareable SIP-0002 HTLC invoice (contains zero secret preimage material).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtlcInvoice {
    pub htlc_digest_hex: String,
    pub receiver_pk_hex: String,
    #[serde(default)]
    pub fed_id_hex: Option<String>,
    pub amount_grains: u64,
}

/// Verify that an incoming Federation A HTLC lock's absolute `locktime` satisfies the strict
/// safety margin above Federation A's attested BFT `epoch_timestamp` AND above Federation B's
/// outgoing HTLC timeout (`alice_locktime >= fed_a_epoch_ts + max(min_margin, fed_b_locktime_secs + min_margin)`).
pub fn verify_htlc_locktime_margin(
    alice_locktime: u64,
    fed_a_epoch_timestamp: u64,
    fed_b_locktime_secs: u64,
    min_locktime_margin_secs: u64,
) -> ScrupleResult<()> {
    let required_offset = fed_b_locktime_secs
        .saturating_add(min_locktime_margin_secs)
        .max(min_locktime_margin_secs);
    let min_alice_locktime = fed_a_epoch_timestamp.saturating_add(required_offset);
    if alice_locktime < min_alice_locktime {
        return Err(ScrupleError::Htlc(format!(
            "Fed A HTLC locktime {alice_locktime} is too tight/expired relative to Fed A epoch_timestamp {fed_a_epoch_timestamp} and Fed B timeout {fed_b_locktime_secs}s (require >= {min_alice_locktime}, safety margin {min_locktime_margin_secs}s)"
        )));
    }
    Ok(())
}

impl<T, S, P, C> ScrupleEcashEngine<T, S, P, C>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    P: StarkProverBackend,
    C: ScrupleClock,
{
    /// Generate a fresh CSPRNG 32-byte HTLC preimage, persist its [`HtlcSecretRecord`] in the
    /// encrypted vault (binding `amount_grains` and optional `fed_id` for C8 Gate 2), and return
    /// `(HtlcInvoice, Zeroizing<preimage>)`.
    pub async fn htlc_create_invoice(
        &mut self,
        fed_id: Option<&Hash32>,
        amount_grains: u64,
    ) -> ScrupleResult<(HtlcInvoice, Zeroizing<Hash32>)> {
        if amount_grains == 0 {
            return Err(ScrupleError::InvalidArgument(
                "HTLC invoice amount must be greater than 0 grains".into(),
            ));
        }
        self.htlc_create_invoice_with_alg(fed_id, amount_grains, HtlcHashAlgorithm::Blake3, "")
            .await
    }

    /// Generate a fresh CSPRNG 32-byte HTLC preimage using either native BLAKE3 (`0x02`) or
    /// cross-protocol SHA-256 (`0x03`), persist its encrypted [`HtlcSecretRecord`] (supporting
    /// `amount_grains == 0` for open-amount swap invoices), and return `(HtlcInvoice, Zeroizing<preimage>)`.
    pub async fn htlc_create_invoice_with_alg(
        &mut self,
        fed_id: Option<&Hash32>,
        amount_grains: u64,
        hash_alg: HtlcHashAlgorithm,
        memo: &str,
    ) -> ScrupleResult<(HtlcInvoice, Zeroizing<Hash32>)> {
        if memo.len() > MAX_MEMO_LEN {
            return Err(ScrupleError::InvalidArgument(format!(
                "HTLC invoice memo length {} bytes exceeds maximum {MAX_MEMO_LEN} UTF-8 bytes",
                memo.len()
            )));
        }
        let mut preimage = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(preimage.as_mut());
        let htlc_digest = match hash_alg {
            HtlcHashAlgorithm::Blake3 => compute_htlc_digest(&preimage),
            HtlcHashAlgorithm::Sha256 => compute_htlc_sha256_digest(&preimage),
        };
        let htlc_digest_hex = hex::encode(htlc_digest);
        let fed_id_hex = fed_id.map(hex::encode);
        let now = self.clock.now_secs();

        self.state.htlc_secrets.insert(
            htlc_digest_hex.clone(),
            HtlcSecretRecord {
                htlc_digest_hex: htlc_digest_hex.clone(),
                preimage_hex: hex::encode(*preimage),
                fed_id_hex: fed_id_hex.clone(),
                amount_grains,
                hash_alg,
                memo: memo.trim().to_string(),
                locktime: 0,
                created_at: now,
            },
        );
        self.save().await?;

        let invoice = HtlcInvoice {
            htlc_digest_hex,
            receiver_pk_hex: self.user_lock_pubkey_hex(),
            fed_id_hex,
            amount_grains,
        };
        Ok((invoice, preimage))
    }

    /// Look up a persisted HTLC preimage by its 64-hex `htlc_digest` (if generated by this wallet).
    pub fn find_htlc_preimage(&self, htlc_digest_hex: &str) -> Option<Zeroizing<Hash32>> {
        let key = htlc_digest_hex.trim().to_ascii_lowercase();
        let rec = self.state.htlc_secrets.get(&key)?;
        let bytes = hex::decode(rec.preimage_hex.trim()).ok()?;
        let arr: Hash32 = bytes.try_into().ok()?;
        Some(Zeroizing::new(arr))
    }

    /// Look up a persisted HTLC preimage matching BOTH `htlc_digest_hex` AND `hash_alg`
    /// (verifying that `H(preimage) == digest` under the requested algorithm).
    pub fn find_htlc_preimage_for_alg(
        &self,
        htlc_digest_hex: &str,
        hash_alg: HtlcHashAlgorithm,
    ) -> Option<Zeroizing<Hash32>> {
        let key = htlc_digest_hex.trim().to_ascii_lowercase();
        let rec = self.state.htlc_secrets.get(&key)?;
        let bytes = hex::decode(rec.preimage_hex.trim()).ok()?;
        let arr: Hash32 = bytes.try_into().ok()?;
        let computed = match hash_alg {
            HtlcHashAlgorithm::Blake3 => compute_htlc_digest(&arr),
            HtlcHashAlgorithm::Sha256 => compute_htlc_sha256_digest(&arr),
        };
        if hex::encode(computed) == key {
            Some(Zeroizing::new(arr))
        } else {
            None
        }
    }

    /// Delete a stored HTLC invoice preimage record by its 64-hex digest.
    pub async fn delete_htlc_invoice(&mut self, htlc_digest_hex: &str) -> ScrupleResult<bool> {
        let key = htlc_digest_hex.trim().to_ascii_lowercase();
        let removed = self.state.htlc_secrets.remove(&key).is_some();
        if removed {
            self.save().await?;
        }
        Ok(removed)
    }

    fn record_outgoing_htlc_token(
        &mut self,
        fed_id: Hash32,
        memo: &str,
        lock: &LockDescriptor,
        res: &mut SendResult,
    ) {
        let Ok(tok) = TokenV1::decode_string(&res.token) else {
            return;
        };
        let Some(first_note) = tok.notes.first() else {
            return;
        };
        let lock_hash = lock.lock_hash();
        let note_id = compute_note_id(&first_note.secret);
        let Ok(cm) = compute_commitment(
            &fed_id,
            first_note.tree_id,
            first_note.amount,
            &lock_hash,
            &note_id,
        ) else {
            return;
        };
        let nf = compute_nullifier(&fed_id, first_note.tree_id, &cm, &first_note.secret);
        let out_id = self.state.allocate_local_id("out");
        res.outgoing_id = Some(out_id.clone());
        self.state.outgoing_tokens.insert(
            0,
            OutgoingTokenRecord {
                id: out_id,
                fed_id,
                amount_grains: res.amount_grains,
                fee_grains: res.fee_grains,
                memo: memo.to_string(),
                token: res.token.clone(),
                tree_id: first_note.tree_id,
                leaf_indices: vec![first_note.leaf_index],
                nullifiers_hex: vec![hex::encode(nf)],
                created_at: self.clock.now_secs(),
                status: OutgoingTokenStatus::Unclaimed,
                send_counter: None,
                has_lock_descriptor: true,
            },
        );
        self.state.prune_outgoing_tokens();
    }

    /// Mint an HTLC-locked `scashA...` note on `fed_id` whose absolute `locktime` is anchored
    /// strictly to the federation's ML-DSA-65 attested `epoch_timestamp + locktime_secs_from_now`.
    pub async fn htlc_create_note(
        &mut self,
        fed_id: &Hash32,
        amount_grains: u64,
        htlc_digest: Hash32,
        receiver_pk: [u8; PK_LEN],
        locktime_secs_from_now: u64,
        memo: &str,
    ) -> ScrupleResult<(SendResult, HtlcLock)> {
        if amount_grains == 0 {
            return Err(ScrupleError::InvalidArgument(
                "HTLC amount must be greater than 0 grains".into(),
            ));
        }
        if locktime_secs_from_now == 0 {
            return Err(ScrupleError::Htlc(
                "HTLC locktime_secs_from_now must be > 0 so sender refund path is reachable".into(),
            ));
        }
        if memo.len() > MAX_MEMO_LEN {
            return Err(ScrupleError::InvalidArgument(format!(
                "HTLC memo length {} bytes exceeds SIP-0002 maximum of {MAX_MEMO_LEN} UTF-8 bytes",
                memo.len()
            )));
        }
        if receiver_pk == [0u8; PK_LEN] {
            return Err(ScrupleError::Htlc(
                "invalid recipient SQIsign public key: all-zero base curve".into(),
            ));
        }
        validate_public_key_curve(&receiver_pk).map_err(|e| {
            ScrupleError::Htlc(format!("invalid recipient SQIsign public key: {e}"))
        })?;
        let (_info, synced_root) = self.sync_federation(fed_id).await?;
        let abs_locktime = synced_root
            .epoch_timestamp
            .checked_add(locktime_secs_from_now)
            .ok_or_else(|| ScrupleError::Htlc("HTLC locktime overflow".into()))?;
        let lock = HtlcLock {
            htlc_digest,
            receiver_pk,
            locktime: abs_locktime,
            refund_pk: self.user_lock_pk,
        };
        let lock_desc = LockDescriptor::Htlc(lock.clone());
        let mut res = self
            .send_internal(
                fed_id,
                amount_grains,
                memo,
                Some(lock_desc.clone()),
                None,
                EcashTxKind::SendBearer,
            )
            .await?;
        self.record_outgoing_htlc_token(*fed_id, memo, &lock_desc, &mut res);
        self.save().await?;
        Ok((res, lock))
    }

    /// Mint a SHA-256 HTLC-locked (`0x03`, cross-protocol atomic swap compatible) `scashA...` note
    /// on `fed_id` whose absolute `locktime` is anchored strictly to the federation's ML-DSA-65
    /// attested `epoch_timestamp + locktime_secs_from_now`.
    ///
    /// Fails closed unless the federation quorum advertises support for `LOCK_TAG_HTLC_SHA256` (`0x03`),
    /// checked strictly BEFORE any note consolidation or swap.
    pub async fn htlc_create_sha256_note(
        &mut self,
        fed_id: &Hash32,
        amount_grains: u64,
        htlc_digest: Hash32,
        receiver_pk: [u8; PK_LEN],
        locktime_secs_from_now: u64,
        memo: &str,
    ) -> ScrupleResult<(SendResult, HtlcSha256Lock)> {
        if amount_grains == 0 {
            return Err(ScrupleError::InvalidArgument(
                "HTLC amount must be greater than 0 grains".into(),
            ));
        }
        if locktime_secs_from_now == 0 {
            return Err(ScrupleError::Htlc(
                "HTLC locktime_secs_from_now must be > 0 so sender refund path is reachable".into(),
            ));
        }
        if memo.len() > MAX_MEMO_LEN {
            return Err(ScrupleError::InvalidArgument(format!(
                "HTLC memo length {} bytes exceeds SIP-0002 maximum of {MAX_MEMO_LEN} UTF-8 bytes",
                memo.len()
            )));
        }
        if receiver_pk == [0u8; PK_LEN] {
            return Err(ScrupleError::Htlc(
                "invalid recipient SQIsign public key: all-zero base curve".into(),
            ));
        }
        validate_public_key_curve(&receiver_pk).map_err(|e| {
            ScrupleError::Htlc(format!("invalid recipient SQIsign public key: {e}"))
        })?;
        let (info, synced_root) = self.sync_federation(fed_id).await?;
        if !info.supports_lock_tag(LOCK_TAG_HTLC_SHA256) {
            return Err(ScrupleError::Htlc(
                "federation quorum does not advertise SHA-256 HTLC lock support (tag 0x03)".into(),
            ));
        }
        let abs_locktime = synced_root
            .epoch_timestamp
            .checked_add(locktime_secs_from_now)
            .ok_or_else(|| ScrupleError::Htlc("HTLC locktime overflow".into()))?;
        let lock = HtlcSha256Lock {
            htlc_digest,
            receiver_pk,
            locktime: abs_locktime,
            refund_pk: self.user_lock_pk,
        };
        let lock_desc = LockDescriptor::HtlcSha256(lock.clone());
        let mut res = self
            .send_internal(
                fed_id,
                amount_grains,
                memo,
                Some(lock_desc.clone()),
                None,
                EcashTxKind::SendBearer,
            )
            .await?;
        self.record_outgoing_htlc_token(*fed_id, memo, &lock_desc, &mut res);
        self.save().await?;
        Ok((res, lock))
    }

    /// Claim an HTLC-locked (BLAKE3 `0x02` or SHA-256 `0x03`) `scashA...` note using `preimage`
    /// and this wallet's SQIsign keypair. Enforces all 5 C8 preimage-reveal safety gates BEFORE
    /// calling `/v1/swap`.
    pub async fn htlc_claim(
        &mut self,
        token_str: &str,
        preimage: Hash32,
    ) -> ScrupleResult<(EcashNote, SwapResponse)> {
        let blake3_digest_hex = hex::encode(compute_htlc_digest(&preimage));
        let sha256_digest_hex = hex::encode(compute_htlc_sha256_digest(&preimage));
        let (outcome, swap_opt) = self
            .receive_tokens_internal(
                &[token_str],
                ReceiveLockMode::HtlcClaim(preimage),
                EcashTxKind::Receive,
                true,
                None,
            )
            .await?;
        let removed_blake3 = self.state.htlc_secrets.remove(&blake3_digest_hex).is_some();
        let removed_sha256 = self.state.htlc_secrets.remove(&sha256_digest_hex).is_some();
        if removed_blake3 || removed_sha256 {
            let _ = self.save().await;
        }
        let swap = swap_opt.ok_or_else(|| {
            ScrupleError::InvalidResponse("HTLC claim swap response unavailable".into())
        })?;
        Ok((outcome.note, swap))
    }

    /// Reclaim an expired HTLC-locked `scashA...` note via the refund path once attested
    /// `epoch_timestamp >= locktime`.
    pub async fn htlc_refund(
        &mut self,
        token_str: &str,
    ) -> ScrupleResult<(EcashNote, SwapResponse)> {
        let stripped = strip_token_uri_prefix(token_str).to_string();
        let (outcome, swap_opt) = self
            .receive_tokens_internal(
                &[token_str],
                ReceiveLockMode::HtlcRefund,
                EcashTxKind::Reclaim,
                true,
                None,
            )
            .await?;
        let mut updated_outbox = false;
        for out in &mut self.state.outgoing_tokens {
            if out.status == OutgoingTokenStatus::Unclaimed
                && (out.token == stripped || out.token == token_str)
            {
                out.status = OutgoingTokenStatus::Reclaimed;
                updated_outbox = true;
            }
        }
        if updated_outbox {
            self.state.prune_outgoing_tokens();
            let _ = self.save().await;
        }
        let swap = swap_opt.ok_or_else(|| {
            ScrupleError::InvalidResponse("HTLC refund swap response unavailable".into())
        })?;
        Ok((outcome.note, swap))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ecash::engine::tests::{
        build_valid_bucket0_subtree_and_root, make_test_3of4_with_keys, DummyProver, FixedClock,
        MemStorage,
    };
    use crate::traits::{HttpResponse, TransportError};
    use crate::Network;
    use async_trait::async_trait;
    use scruple_cash_core::{
        compute_commitment, compute_note_id, CheckStateRequest, CheckStateResponse, CompactNote,
        FederationInfo, MerkleRootResponse, MerkleSubtreeResponse, NullifierState, SwapRequest,
        SwapResponse, TokenV1, SUITE_PQ_STARK_BLAKE3, TOKEN_VERSION_V1,
    };
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    struct HtlcMockTransport {
        info: FederationInfo,
        sks: Vec<fips204::ml_dsa_65::PrivateKey>,
        root: Mutex<MerkleRootResponse>,
        subtree: Mutex<MerkleSubtreeResponse>,
        checkstate: Mutex<NullifierState>,
        swap_calls: Mutex<usize>,
    }

    #[async_trait(?Send)]
    impl ScrupleTransport for HtlcMockTransport {
        async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
            if url.ends_with("/v1/info") {
                return Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&self.info).unwrap(),
                });
            }
            if url.contains("/v1/merkle/root") {
                return Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&*self.root.lock().unwrap()).unwrap(),
                });
            }
            if url.contains("/v1/merkle/subtree") {
                return Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&*self.subtree.lock().unwrap()).unwrap(),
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
                let st = *self.checkstate.lock().unwrap();
                let resp = CheckStateResponse {
                    tree_id: req.tree_id,
                    states: vec![st; req.nullifiers.len()],
                    preimages: Vec::new(),
                };
                return Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&resp).unwrap(),
                });
            }
            if url.ends_with("/v1/swap") {
                *self.swap_calls.lock().unwrap() += 1;
                let req: SwapRequest = serde_json::from_str(body_json).unwrap();
                let cur_root = self.root.lock().unwrap().clone();
                let cur_sub = self.subtree.lock().unwrap().clone();
                let mut leaves: Vec<(u32, Hash32)> = cur_sub
                    .leaves
                    .iter()
                    .take(cur_root.leaf_count as usize)
                    .enumerate()
                    .map(|(i, cm)| (i as u32, *cm))
                    .collect();
                let new_leaf_idx = cur_root.leaf_count;
                leaves.push((new_leaf_idx, req.out_commitments[0]));
                let (updated_root, updated_sub) = build_valid_bucket0_subtree_and_root(
                    &self.info,
                    &self.sks,
                    req.out_tree_id,
                    cur_root.epoch_id + 1,
                    cur_root.epoch_timestamp,
                    &leaves,
                );
                let resp = SwapResponse {
                    request_id: req.request_id,
                    out_tree_id: req.out_tree_id,
                    leaf_indices: vec![new_leaf_idx],
                    new_root: updated_root.anchor_root,
                    epoch_id: updated_root.epoch_id,
                    epoch_timestamp: updated_root.epoch_timestamp,
                    guardian_sigs: updated_root.guardian_sigs.clone(),
                };
                *self.root.lock().unwrap() = updated_root;
                *self.subtree.lock().unwrap() = updated_sub;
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

    #[tokio::test]
    async fn htlc_claim_enforces_all_5_preimage_gates_and_exact_locktime_boundary() {
        // 0. Locktime margin verification (`MIN_HTLC_LOCKTIME_MARGIN_SECS = 300`).
        assert!(
            verify_htlc_locktime_margin(2_000, 1_000, 600, MIN_HTLC_LOCKTIME_MARGIN_SECS).is_ok()
        );
        assert!(
            verify_htlc_locktime_margin(1_899, 1_000, 600, MIN_HTLC_LOCKTIME_MARGIN_SECS).is_err()
        );

        let mnemonic = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";
        let (info, sks) = make_test_3of4_with_keys(1);
        let fed_id = info.federation_id;
        let base_url = info.custody.guardians[0].url.clone();
        let active_tree = info.trees.active_tree_id;
        let (init_root, init_sub) =
            build_valid_bucket0_subtree_and_root(&info, &sks, active_tree, 1, 1_000, &[]);

        let transport = Arc::new(HtlcMockTransport {
            info: info.clone(),
            sks: sks.clone(),
            root: Mutex::new(init_root),
            subtree: Mutex::new(init_sub),
            checkstate: Mutex::new(NullifierState::Spent),
            swap_calls: Mutex::new(0),
        });
        let storage = Arc::new(MemStorage(Mutex::new(BTreeMap::new())));
        let prover = Arc::new(DummyProver);
        let clock = Arc::new(FixedClock(1_000));

        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            mnemonic,
            Network::Mainnet,
            "htlc_test".into(),
            transport.clone(),
            storage,
            prover,
            clock,
        )
        .await
        .unwrap();
        engine
            .join_federation(std::slice::from_ref(&base_url), None)
            .await
            .unwrap();

        let (invoice, preimage) = engine
            .htlc_create_invoice(Some(&fed_id), 10_000)
            .await
            .unwrap();
        let digest = compute_htlc_digest(&preimage);
        assert_eq!(hex::encode(digest), invoice.htlc_digest_hex);
        let my_pk = engine.user_lock_pk;
        let other_pk = [0x99u8; PK_LEN];

        let make_htlc_token = |notes: Vec<CompactNote>| -> String {
            TokenV1 {
                version: TOKEN_VERSION_V1,
                suite_id: SUITE_PQ_STARK_BLAKE3,
                fed_id,
                gateway_url: base_url.clone(),
                memo: "htlc".into(),
                notes,
            }
            .encode_string()
            .unwrap()
        };

        let make_note = |amount: u64, lock: HtlcLock, secret_byte: u8| -> CompactNote {
            CompactNote {
                tree_id: active_tree,
                leaf_index: 0,
                amount,
                secret: [secret_byte; 32],
                lock_desc: Some(LockDescriptor::Htlc(lock).to_bytes()),
            }
        };

        // Gate 1: Reject >1 note (decoy bundling attack).
        let lock_ok = HtlcLock {
            htlc_digest: digest,
            receiver_pk: my_pk,
            locktime: 1_500,
            refund_pk: my_pk,
        };
        let multi_tok = make_htlc_token(vec![
            make_note(10_000, lock_ok.clone(), 1),
            make_note(5_000, lock_ok.clone(), 2),
        ]);
        let err1 = engine.htlc_claim(&multi_tok, *preimage).await.unwrap_err();
        assert!(err1.to_string().contains("exactly 1 note"), "got: {err1}");

        // Gate 2a: Reject wrong preimage.
        let single_tok = make_htlc_token(vec![make_note(10_000, lock_ok.clone(), 3)]);
        let err2a = engine.htlc_claim(&single_tok, [0x11; 32]).await.unwrap_err();
        assert!(
            err2a.to_string().contains("does not match HTLC digest"),
            "got: {err2a}"
        );

        // Gate 2b: Reject underpaid HTLC vs stored HtlcSecretRecord (`5_000 < 10_000`).
        let underpaid_tok = make_htlc_token(vec![make_note(5_000, lock_ok.clone(), 4)]);
        let err2b = engine
            .htlc_claim(&underpaid_tok, *preimage)
            .await
            .unwrap_err();
        assert!(
            err2b.to_string().contains("expected invoice amount"),
            "got: {err2b}"
        );

        // Gate 3: Reject mismatched receiver_pk.
        let wrong_rx = HtlcLock {
            htlc_digest: digest,
            receiver_pk: other_pk,
            locktime: 1_500,
            refund_pk: my_pk,
        };
        let wrong_rx_tok = make_htlc_token(vec![make_note(10_000, wrong_rx, 5)]);
        let err3 = engine
            .htlc_claim(&wrong_rx_tok, *preimage)
            .await
            .unwrap_err();
        assert!(err3.to_string().contains("receiver_pk"), "got: {err3}");

        // Gate 4: Exact attested-epoch locktime boundary (`attested_ts == locktime == 1_000`).
        // At `==`, claim MUST fail BEFORE revealing preimage, whereas refund MUST succeed!
        let boundary_lock = HtlcLock {
            htlc_digest: digest,
            receiver_pk: my_pk,
            locktime: 1_000,
            refund_pk: my_pk,
        };
        let boundary_tok = make_htlc_token(vec![make_note(10_000, boundary_lock.clone(), 6)]);
        let err4 = engine
            .htlc_claim(&boundary_tok, *preimage)
            .await
            .unwrap_err();
        assert!(err4.to_string().contains("already expired"), "got: {err4}");

        // Refund before locktime (`attested_ts = 1_000 < locktime = 1_500`) MUST fail!
        let early_refund_err = engine.htlc_refund(&single_tok).await.unwrap_err();
        assert!(
            early_refund_err.to_string().contains("not yet reached"),
            "got: {early_refund_err}"
        );

        // Gate 5: Reject claim when quorum `/v1/checkstate` returns SPENT (ZERO `/v1/swap` calls!).
        let valid_tok = make_htlc_token(vec![make_note(10_000, lock_ok, 7)]);
        let err5 = engine.htlc_claim(&valid_tok, *preimage).await.unwrap_err();
        assert!(err5.to_string().contains("not UNSPENT"), "got: {err5}");
        assert_eq!(
            *transport.swap_calls.lock().unwrap(),
            0,
            "preimage MUST NEVER be sent to /v1/swap when any of the 5 C8 gates fails"
        );

        // Verify that refund at exact boundary (`attested_ts == locktime == 1_000`) succeeds end-to-end!
        let refund_lh = LockDescriptor::Htlc(boundary_lock).lock_hash();
        let refund_cm = compute_commitment(
            &fed_id,
            active_tree,
            10_000,
            &refund_lh,
            &compute_note_id(&[6u8; 32]),
        )
        .unwrap();
        let (signed_root, sub_resp) = build_valid_bucket0_subtree_and_root(
            &info,
            &sks,
            active_tree,
            2,
            1_000,
            &[(0, refund_cm)],
        );
        *transport.root.lock().unwrap() = signed_root;
        *transport.subtree.lock().unwrap() = sub_resp;
        let (refunded, _) = engine.htlc_refund(&boundary_tok).await.unwrap();
        assert_eq!(refunded.amount, 9_999);
        assert_eq!(*transport.swap_calls.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn htlc_sha256_lock_claim_cross_domain_rejection_and_refund() {
        use scruple_cash_core::{LockWitness, LOCK_TAG_HTLC, LOCK_TAG_P2PK};

        let mnemonic = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";
        let (info, sks) = make_test_3of4_with_keys(1);
        let fed_id = info.federation_id;
        let base_url = info.custody.guardians[0].url.clone();
        let active_tree = info.trees.active_tree_id;
        let (init_root, init_sub) =
            build_valid_bucket0_subtree_and_root(&info, &sks, active_tree, 1, 1_000, &[]);

        struct Sha256HtlcTransport {
            info: FederationInfo,
            sks: Vec<fips204::ml_dsa_65::PrivateKey>,
            leaf_cms: Mutex<Vec<(u32, Hash32)>>,
            root: Mutex<MerkleRootResponse>,
            subtree: Mutex<MerkleSubtreeResponse>,
            checkstate: Mutex<NullifierState>,
            captured_witnesses: Mutex<Vec<LockWitness>>,
        }

        #[async_trait(?Send)]
        impl ScrupleTransport for Sha256HtlcTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/v1/info") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.info).unwrap(),
                    });
                }
                if url.contains("/v1/merkle/root") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&*self.root.lock().unwrap()).unwrap(),
                    });
                }
                if url.contains("/v1/merkle/subtree") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&*self.subtree.lock().unwrap()).unwrap(),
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
                if url.ends_with("/v1/checkstate") {
                    let req: CheckStateRequest = serde_json::from_str(body_json).unwrap();
                    let st = *self.checkstate.lock().unwrap();
                    let resp = CheckStateResponse {
                        tree_id: req.tree_id,
                        states: vec![st; req.nullifiers.len()],
                        preimages: Vec::new(),
                    };
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&resp).unwrap(),
                    });
                }
                if url.ends_with("/v1/swap") {
                    let req: SwapRequest = serde_json::from_str(body_json).unwrap();
                    for auth in &req.lock_witnesses {
                        self.captured_witnesses
                            .lock()
                            .unwrap()
                            .push(auth.witness.clone());
                    }
                    let cur_root = self.root.lock().unwrap().clone();
                    let mut leaves = self.leaf_cms.lock().unwrap().clone();
                    let new_leaf_idx = cur_root.leaf_count;
                    leaves.push((new_leaf_idx, req.out_commitments[0]));
                    *self.leaf_cms.lock().unwrap() = leaves.clone();
                    let (updated_root, updated_sub) = build_valid_bucket0_subtree_and_root(
                        &self.info,
                        &self.sks,
                        req.out_tree_id,
                        cur_root.epoch_id + 1,
                        cur_root.epoch_timestamp,
                        &leaves,
                    );
                    let resp = SwapResponse {
                        request_id: req.request_id,
                        out_tree_id: req.out_tree_id,
                        leaf_indices: vec![new_leaf_idx],
                        new_root: updated_root.anchor_root,
                        epoch_id: updated_root.epoch_id,
                        epoch_timestamp: updated_root.epoch_timestamp,
                        guardian_sigs: updated_root.guardian_sigs.clone(),
                    };
                    *self.root.lock().unwrap() = updated_root;
                    *self.subtree.lock().unwrap() = updated_sub;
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

        // Default `info` advertises legacy `[0x01, 0x02]` only (no `0x03`).
        assert_eq!(
            info.effective_supported_lock_tags(),
            vec![LOCK_TAG_P2PK, LOCK_TAG_HTLC]
        );
        let transport = Arc::new(Sha256HtlcTransport {
            info: info.clone(),
            sks: sks.clone(),
            leaf_cms: Mutex::new(Vec::new()),
            root: Mutex::new(init_root),
            subtree: Mutex::new(init_sub),
            checkstate: Mutex::new(NullifierState::Unspent),
            captured_witnesses: Mutex::new(Vec::new()),
        });
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            mnemonic,
            Network::Mainnet,
            "htlc_sha256_test".into(),
            transport.clone(),
            Arc::new(MemStorage(Mutex::new(BTreeMap::new()))),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_000)),
        )
        .await
        .unwrap();
        engine
            .join_federation(std::slice::from_ref(&base_url), None)
            .await
            .unwrap();

        let my_pk = engine.user_lock_pk;
        let preimage = [0x5Au8; 32];
        let sha256_digest = compute_htlc_sha256_digest(&preimage);
        let blake3_digest = compute_htlc_digest(&preimage);
        assert_ne!(sha256_digest, blake3_digest);

        // Capability gate: creating a `0x03` SHA-256 HTLC note fails closed when federation
        // does not advertise `LOCK_TAG_HTLC_SHA256`.
        let cap_err = engine
            .htlc_create_sha256_note(&fed_id, 10_000, sha256_digest, my_pk, 600, "swap")
            .await
            .unwrap_err();
        assert!(cap_err.to_string().contains("0x03"), "got: {cap_err}");

        // Cross-domain rejection: a `0x03` lock carrying the BLAKE3 digest rejects the preimage
        // before sending any `/v1/swap`.
        let wrong_domain_lock = HtlcSha256Lock {
            htlc_digest: blake3_digest,
            receiver_pk: my_pk,
            locktime: 1_500,
            refund_pk: my_pk,
        };
        let wrong_domain_tok = TokenV1 {
            version: TOKEN_VERSION_V1,
            suite_id: SUITE_PQ_STARK_BLAKE3,
            fed_id,
            gateway_url: base_url.clone(),
            memo: "wrong-domain".into(),
            notes: vec![CompactNote {
                tree_id: active_tree,
                leaf_index: 0,
                amount: 10_000,
                secret: [0x21u8; 32],
                lock_desc: Some(LockDescriptor::HtlcSha256(wrong_domain_lock).to_bytes()),
            }],
        }
        .encode_string()
        .unwrap();
        let err_domain = engine
            .htlc_claim(&wrong_domain_tok, preimage)
            .await
            .unwrap_err();
        assert!(
            err_domain.to_string().contains("SHA-256 HTLC digest"),
            "got: {err_domain}"
        );
        assert!(transport.captured_witnesses.lock().unwrap().is_empty());

        // Plain `receive_token` MUST reject `0x03` SHA-256 HTLC notes.
        let ok_lock = HtlcSha256Lock {
            htlc_digest: sha256_digest,
            receiver_pk: my_pk,
            locktime: 1_500,
            refund_pk: my_pk,
        };
        let claim_secret = [0x33u8; 32];
        let claim_lh = LockDescriptor::HtlcSha256(ok_lock.clone()).lock_hash();
        let claim_cm = compute_commitment(
            &fed_id,
            active_tree,
            10_000,
            &claim_lh,
            &compute_note_id(&claim_secret),
        )
        .unwrap();
        let refund_lock = HtlcSha256Lock {
            htlc_digest: sha256_digest,
            receiver_pk: my_pk,
            locktime: 1_000,
            refund_pk: my_pk,
        };
        let refund_secret = [0x44u8; 32];
        let refund_lh = LockDescriptor::HtlcSha256(refund_lock.clone()).lock_hash();
        let refund_cm = compute_commitment(
            &fed_id,
            active_tree,
            8_000,
            &refund_lh,
            &compute_note_id(&refund_secret),
        )
        .unwrap();
        let initial_leaves = vec![(0, claim_cm), (1, refund_cm)];
        let (signed_root, sub_resp) = build_valid_bucket0_subtree_and_root(
            &info,
            &sks,
            active_tree,
            2,
            1_000,
            &initial_leaves,
        );
        *transport.leaf_cms.lock().unwrap() = initial_leaves;
        *transport.root.lock().unwrap() = signed_root;
        *transport.subtree.lock().unwrap() = sub_resp;

        let claim_tok = TokenV1 {
            version: TOKEN_VERSION_V1,
            suite_id: SUITE_PQ_STARK_BLAKE3,
            fed_id,
            gateway_url: base_url.clone(),
            memo: "sha256-claim".into(),
            notes: vec![CompactNote {
                tree_id: active_tree,
                leaf_index: 0,
                amount: 10_000,
                secret: claim_secret,
                lock_desc: Some(LockDescriptor::HtlcSha256(ok_lock).to_bytes()),
            }],
        }
        .encode_string()
        .unwrap();
        assert!(engine.receive_token(&claim_tok).await.is_err());

        // Valid `htlc_claim` succeeds and submits `LockWitness::HtlcSha256(Claim)`.
        let (claimed, _) = engine.htlc_claim(&claim_tok, preimage).await.unwrap();
        assert_eq!(claimed.amount, 9_999);

        // Valid `htlc_refund` at exact locktime boundary succeeds and submits `LockWitness::HtlcSha256(Refund)`.
        let refund_tok = TokenV1 {
            version: TOKEN_VERSION_V1,
            suite_id: SUITE_PQ_STARK_BLAKE3,
            fed_id,
            gateway_url: base_url,
            memo: "sha256-refund".into(),
            notes: vec![CompactNote {
                tree_id: active_tree,
                leaf_index: 1,
                amount: 8_000,
                secret: refund_secret,
                lock_desc: Some(LockDescriptor::HtlcSha256(refund_lock).to_bytes()),
            }],
        }
        .encode_string()
        .unwrap();
        let (refunded, _) = engine.htlc_refund(&refund_tok).await.unwrap();
        assert_eq!(refunded.amount, 7_999);

        let witnesses = transport.captured_witnesses.lock().unwrap();
        assert_eq!(witnesses.len(), 2);
        assert!(matches!(
            witnesses[0],
            LockWitness::HtlcSha256(scruple_cash_core::HtlcWitness::Claim { .. })
        ));
        assert!(matches!(
            witnesses[1],
            LockWitness::HtlcSha256(scruple_cash_core::HtlcWitness::Refund { .. })
        ));
    }

    #[tokio::test]
    async fn htlc_invoice_with_alg_and_sha256_capability_gate_blocks_before_swaps() {
        let mnemonic = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";
        let (info, sks) = make_test_3of4_with_keys(1);
        let fed_id = info.federation_id;
        let base_url = info.custody.guardians[0].url.clone();
        let active_tree = info.trees.active_tree_id;
        let (init_root, init_sub) =
            build_valid_bucket0_subtree_and_root(&info, &sks, active_tree, 1, 2_000, &[]);

        let transport = Arc::new(HtlcMockTransport {
            info: info.clone(),
            sks: sks.clone(),
            root: Mutex::new(init_root),
            subtree: Mutex::new(init_sub),
            checkstate: Mutex::new(NullifierState::Unspent),
            swap_calls: Mutex::new(0),
        });
        let storage = Arc::new(MemStorage(Mutex::new(BTreeMap::new())));
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            mnemonic,
            Network::Mainnet,
            "htlc_gate_test".into(),
            transport.clone(),
            storage,
            Arc::new(DummyProver),
            Arc::new(FixedClock(2_000)),
        )
        .await
        .unwrap();
        engine
            .join_federation(std::slice::from_ref(&base_url), None)
            .await
            .unwrap();

        // 1. Open-amount SHA-256 & BLAKE3 invoices persist with distinct digests and delete cleanly.
        let (inv_b3, pre_b3) = engine
            .htlc_create_invoice_with_alg(None, 0, HtlcHashAlgorithm::Blake3, "native swap")
            .await
            .unwrap();
        let (inv_sha, pre_sha) = engine
            .htlc_create_invoice_with_alg(Some(&fed_id), 25_000, HtlcHashAlgorithm::Sha256, "ln swap")
            .await
            .unwrap();
        assert_eq!(
            engine
                .find_htlc_preimage_for_alg(&inv_b3.htlc_digest_hex, HtlcHashAlgorithm::Blake3)
                .map(|z| *z),
            Some(*pre_b3)
        );
        assert!(
            engine
                .find_htlc_preimage_for_alg(&inv_b3.htlc_digest_hex, HtlcHashAlgorithm::Sha256)
                .is_none()
        );
        assert_eq!(
            engine
                .find_htlc_preimage_for_alg(&inv_sha.htlc_digest_hex, HtlcHashAlgorithm::Sha256)
                .map(|z| *z),
            Some(*pre_sha)
        );
        assert!(engine.delete_htlc_invoice(&inv_b3.htlc_digest_hex).await.unwrap());
        assert!(!engine.delete_htlc_invoice(&inv_b3.htlc_digest_hex).await.unwrap());

        // 2. SHA-256 HTLC creation on a federation lacking `0x03` MUST fail BEFORE any swap/consolidation.
        let rx_pk = engine.user_lock_pk;
        let err = engine
            .htlc_create_sha256_note(&fed_id, 5_000, [0x42; 32], rx_pk, 600, "should fail")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("0x03"), "unexpected err: {err}");
        assert_eq!(
            *transport.swap_calls.lock().unwrap(),
            0,
            "SHA-256 capability gate must reject before any consolidation or swap"
        );

        // 3. Invalid SQIsign recipient curve rejected before any swap.
        let err_pk = engine
            .htlc_create_note(&fed_id, 5_000, [0x42; 32], [0u8; PK_LEN], 600, "bad pk")
            .await
            .unwrap_err();
        assert!(err_pk.to_string().contains("public key"), "got: {err_pk}");
        assert_eq!(*transport.swap_calls.lock().unwrap(), 0);
    }
}
