//! SIP-0002 swaps: send, receive, reclaim, consolidation, retired-tree migration, and crash recovery (`P3-2`).

use std::collections::{BTreeMap, BTreeSet};

use scruple_cash_core::{
    compute_commitment, compute_htlc_digest, compute_htlc_sha256_digest, compute_note_id,
    compute_nullifier, compute_spend_digest, compute_swap_bind_digest, derive_note_secret,
    encrypt_recovery_hint, sign_message, CompactNote, FederationInfo, Hash32, HtlcWitness,
    LockAuthorization, LockDescriptor, LockWitness, MeltState, MerkleRootResponse, MintQuoteState,
    NullifierState, P2pkLock, P2pkWitness, SwapRequest, SwapResponse, TokenV1, BEARER_LOCK_HASH,
    MAX_MEMO_LEN, MAX_SWAP_INPUTS, MAX_URL_LEN, PK_LEN, SUITE_PQ_STARK_BLAKE3, TOKEN_VERSION_V1,
};
use zeroize::Zeroizing;

use super::attest::verify_swap_response;
use super::engine::*;
use super::restore::{HdRestoreOutcome, OutgoingRestoreOutcome};
use super::state::{
    CompletedReceiveEntry, EcashNote, EcashNoteState, EcashTxKind, EcashTxRecord, IssuedMintQuoteRef, OutgoingTokenRecord, OutgoingTokenStatus, PendingMintQuoteRecord, PendingReceiveMode, PendingReceiveRecord,
    PendingSendRecord, PersistedCompactNote,
};
use super::token::strip_token_uri_prefix;
use crate::error::{ScrupleError, ScrupleResult};
use crate::traits::{
    ScrupleClock, ScrupleStorage, ScrupleTransport, StarkOutputWitnessDto, StarkProveRequest,
    StarkProverBackend,
};

/// Truncate `s` to at most `max_bytes` UTF-8 bytes without splitting a multi-byte character.
pub(crate) fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    nostrblue_protocol::scruple_types::truncate_utf8_bytes(s, max_bytes)
}

impl<T, S, P, C> ScrupleEcashEngine<T, S, P, C>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    P: StarkProverBackend,
    C: ScrupleClock,
{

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

    pub(crate) async fn send_internal(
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
        if memo.len() > MAX_MEMO_LEN {
            return Err(ScrupleError::InvalidArgument(format!(
                "memo length {} bytes exceeds SIP-0002 maximum of {MAX_MEMO_LEN} UTF-8 bytes",
                memo.len()
            )));
        }
        let _ = self.sync_note_states(fed_id).await;
        let (info, root_resp) = self.sync_federation(fed_id).await?;
        let pre_gateway_url = self
            .federation_rec(fed_id)?
            .guardian_urls
            .first()
            .cloned()
            .unwrap_or_default();
        if pre_gateway_url.len() > MAX_URL_LEN {
            return Err(ScrupleError::InvalidArgument(format!(
                "gateway_url length {} bytes exceeds SIP-0002 maximum of {MAX_URL_LEN} bytes",
                pre_gateway_url.len()
            )));
        }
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

        let gateway_url = self
            .federation_rec(fed_id)?
            .guardian_urls
            .first()
            .cloned()
            .unwrap_or_default();
        if gateway_url.len() > MAX_URL_LEN {
            return Err(ScrupleError::InvalidArgument(format!(
                "gateway_url length {} bytes exceeds SIP-0002 maximum of {MAX_URL_LEN} bytes",
                gateway_url.len()
            )));
        }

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

        let (recip_secret, send_counter) = match secret_override {
            Some(s) => (Zeroizing::new(s), None),
            None => {
                let sc = self.state.send_counters.allocate_next(fed_id, out_tree_id)?;
                (
                    derive_send_note_secret(&self.master_seed, fed_id, out_tree_id, sc),
                    Some(sc),
                )
            }
        };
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
        // SIP-0002: always attach a 1-to-1 outgoing recovery hint aligned with `out_commitments`
        // (including `send_p2pk` with `secret_override` and HTLC sends) so locked and bearer
        // outgoing tokens remain recoverable via `/v1/restore` if a crash occurs after `/v1/swap`
        // commits and the mint's idempotency cache expires (`P0-12`).
        recovery_hints.push(encrypt_recovery_hint(
            &recip_secret,
            amount_grains,
            &recip_lock_hash,
        )?);

        let request_id = random_request_id("swap_send");
        let bind_digest = compute_swap_bind_digest(&request_id, &recovery_hints);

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
            send_counter,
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
            tx_kind,
        };
        self.set_notes_state(
            &input_note_ids,
            EcashNoteState::PendingSend {
                request_id: request_id.clone(),
            },
        );
        self.state.pending_sends.insert(request_id.clone(), pending);
        self.save().await?;

        self.resume_pending_send_inner(&request_id, Some((info, root_resp)), None)
            .await
    }

    pub async fn resume_pending_send(&mut self, request_id: &str) -> ScrupleResult<SendResult> {
        self.resume_pending_send_inner(request_id, None, None).await
    }

    pub(crate) async fn resume_pending_send_inner(
        &mut self,
        request_id: &str,
        pre_synced: Option<(FederationInfo, MerkleRootResponse)>,
        tx_kind_override: Option<EcashTxKind>,
    ) -> ScrupleResult<SendResult> {
        let mut rec = self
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
            tx_kind_override.unwrap_or(rec.tx_kind)
        };
        let is_internal_self_swap = rec.is_migration || rec.is_consolidation || rec.recipient_amount == 0;

        // Tree-rotation WAL recovery: if the active tree rotated before this send was committed,
        // confirm all inputs are still UNSPENT via quorum checkstate and re-allocate outputs onto
        // the new `active_tree_id` so retries don't permanently fail with HTTP 400.
        if rec.out_tree_id != info.trees.active_tree_id
            && !rec.input_nullifiers.is_empty()
            && let Ok(states) = self
                .checkstate_quorum_agreed(&fed_id, rec.in_tree_id, &rec.input_nullifiers, None)
                .await
            && states
                .iter()
                .all(|st| matches!(st, Some(NullifierState::Unspent)))
        {
            let new_out_tid = info.trees.active_tree_id;
            let mut new_commitments = Vec::new();
            let mut new_hints = Vec::new();
            let mut new_change_counter = None;
            let mut new_send_counter = rec.send_counter;
            let mut new_recip_secret = rec.recipient_secret;
            if rec.change_amount > 0 {
                let cc = self.state.counters.allocate_next(&fed_id, new_out_tid)?;
                let derived = self.derive_hd_output(&fed_id, new_out_tid, cc, rec.change_amount)?;
                new_commitments.push(derived.commitment);
                new_hints.push(derived.recovery_hint);
                new_change_counter = Some(cc);
            }
            if !is_internal_self_swap {
                let recip_lock_hash = match &rec.recipient_lock_desc {
                    Some(bytes) => LockDescriptor::from_bytes(bytes)?.lock_hash(),
                    None => BEARER_LOCK_HASH,
                };
                if rec.send_counter.is_some() {
                    let sc = self.state.send_counters.allocate_next(&fed_id, new_out_tid)?;
                    let derived_secret =
                        derive_send_note_secret(&self.master_seed, &fed_id, new_out_tid, sc);
                    new_recip_secret = *derived_secret;
                    new_send_counter = Some(sc);
                }
                let recip_cm = compute_commitment(
                    &fed_id,
                    new_out_tid,
                    rec.recipient_amount,
                    &recip_lock_hash,
                    &compute_note_id(&new_recip_secret),
                )?;
                new_commitments.push(recip_cm);
                new_hints.push(encrypt_recovery_hint(
                    &new_recip_secret,
                    rec.recipient_amount,
                    &recip_lock_hash,
                )?);
            }
            let new_bind = compute_swap_bind_digest(&rec.request_id, &new_hints);
            rec.out_tree_id = new_out_tid;
            rec.change_counter = new_change_counter;
            rec.send_counter = new_send_counter;
            rec.recipient_secret = new_recip_secret;
            rec.out_commitments = new_commitments;
            rec.recovery_hints = new_hints;
            rec.bind_digest = new_bind;
            self.state
                .pending_sends
                .insert(request_id.to_string(), rec.clone());
            self.save().await?;
        }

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
            Ok(resp) => resp,
            Err(err) => {
                let is_ambiguous_err = matches!(
                    err,
                    ScrupleError::Transport(_) | ScrupleError::CorsBlocked { .. }
                ) || matches!(
                    err,
                    ScrupleError::Api { status, .. } if status >= 500 || status == 408 || status == 429
                );
                if is_ambiguous_err {
                    return Err(ScrupleError::OutcomeAmbiguous {
                        detail: format!(
                            "Swap submission outcome unknown for {} ({err}); WAL lock preserved for automatic recovery",
                            rec.request_id
                        ),
                        recovery_ref: Some(rec.request_id.clone()),
                    });
                }
                return Err(err);
            }
        };

        let swap_known_root = verify_swap_response(
            &info,
            &swap_resp,
            rec.out_commitments.len(),
            &rec.request_id,
            rec.out_tree_id,
            Some(fed_rec.last_attested_epoch_id),
            Some(fed_rec.last_attested_epoch_timestamp),
        )
        .map_err(|err| ScrupleError::OutcomeAmbiguous {
            detail: format!(
                "Swap response verification failed after submit for {} ({err}); WAL lock preserved for recovery",
                rec.request_id
            ),
            recovery_ref: Some(rec.request_id.clone()),
        })?;

        self.record_attested_epoch(&fed_id, swap_known_root.epoch_id, swap_known_root.epoch_timestamp);

        let recip_leaf_opt = if !is_internal_self_swap {
            let recip_leaf = *swap_resp
                .leaf_indices
                .get(recip_output_pos)
                .ok_or_else(|| ScrupleError::OutcomeAmbiguous {
                    detail: format!(
                        "Swap response missing recipient leaf_index for {}",
                        rec.request_id
                    ),
                    recovery_ref: Some(rec.request_id.clone()),
                })?;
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
                .await
                .map_err(|err| ScrupleError::OutcomeAmbiguous {
                    detail: format!(
                        "Swap committed on mint for {} but recipient subtree fetch failed ({err}); automatic recovery will finalize",
                        rec.request_id
                    ),
                    recovery_ref: Some(rec.request_id.clone()),
                })?;
            Some(recip_leaf)
        } else {
            None
        };

        let verified_change = if let (Some(cc), Some(change_secret)) = (rec.change_counter, change_secret_opt) {
            let change_leaf = *swap_resp
                .leaf_indices
                .first()
                .ok_or_else(|| ScrupleError::OutcomeAmbiguous {
                    detail: format!(
                        "Swap committed on mint for {} but response omitted change leaf_index; automatic recovery will finalize",
                        rec.request_id
                    ),
                    recovery_ref: Some(rec.request_id.clone()),
                })?;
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
                .await
                .map_err(|err| ScrupleError::OutcomeAmbiguous {
                    detail: format!(
                        "Swap committed on mint for {} but change subtree fetch failed ({err}); automatic recovery will finalize",
                        rec.request_id
                    ),
                    recovery_ref: Some(rec.request_id.clone()),
                })?;
            Some((cc, change_secret, change_leaf, change_path, change_root))
        } else {
            None
        };

        // Encode `TokenV1` and precompute any outgoing bearer nullifier BEFORE mutating
        // `self.state` (`Spent` / change / `pending_sends.remove`), defensively truncating any
        // legacy pre-existing WAL record exceeding `MAX_MEMO_LEN` / `MAX_URL_LEN` strictly as
        // crash-recovery defense so pre-existing records never loop or corrupt state.
        let (token, outgoing_entry_prep) = if let Some(recip_leaf) = recip_leaf_opt {
            let safe_gateway_url = if rec.gateway_url.len() <= MAX_URL_LEN {
                rec.gateway_url.clone()
            } else {
                String::new()
            };
            let safe_memo = truncate_utf8_bytes(&rec.memo, MAX_MEMO_LEN);
            let encoded = TokenV1 {
                version: TOKEN_VERSION_V1,
                suite_id: rec.suite_id,
                fed_id,
                gateway_url: safe_gateway_url,
                memo: safe_memo,
                notes: vec![CompactNote {
                    tree_id: rec.out_tree_id,
                    leaf_index: recip_leaf,
                    amount: rec.recipient_amount,
                    secret: rec.recipient_secret,
                    lock_desc: rec.recipient_lock_desc.clone(),
                }],
            }
            .encode_string()?;

            let should_track_outgoing = effective_tx_kind == EcashTxKind::SendBearer
                || rec.recipient_lock_desc.is_some();
            let outgoing_prep = if should_track_outgoing {
                let recip_cm = compute_commitment(
                    &fed_id,
                    rec.out_tree_id,
                    rec.recipient_amount,
                    &recip_lock_hash,
                    &recip_note_id,
                )?;
                let recip_nf =
                    compute_nullifier(&fed_id, rec.out_tree_id, &recip_cm, &rec.recipient_secret);
                Some((recip_leaf, hex::encode(recip_nf)))
            } else {
                None
            };
            (encoded, outgoing_prep)
        } else {
            (String::new(), None)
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

        let logged_amount = if is_internal_self_swap {
            rec.change_amount
        } else {
            rec.recipient_amount
        };
        let now_secs = self.clock.now_secs();
        let mut outgoing_id = None;
        if let Some((recip_leaf, recip_nf_hex)) = outgoing_entry_prep {
            // Atomically record BOTH bearer and locked (HTLC / P2PK) outgoing tokens BEFORE
            // removing `pending_sends` so crash recovery never drops committed locked tokens (`P0-12`).
            if let Some(existing) = self
                .state
                .outgoing_tokens
                .iter()
                .find(|t| t.fed_id == fed_id && t.nullifiers_hex.iter().any(|h| h == &recip_nf_hex))
            {
                outgoing_id = Some(existing.id.clone());
            } else {
                let out_id = self.state.allocate_local_id("out");
                outgoing_id = Some(out_id.clone());
                self.state.outgoing_tokens.insert(
                    0,
                    OutgoingTokenRecord {
                        id: out_id,
                        fed_id,
                        amount_grains: rec.recipient_amount,
                        fee_grains: rec.fee_grains,
                        memo: rec.memo.clone(),
                        token: token.clone(),
                        tree_id: rec.out_tree_id,
                        leaf_indices: vec![recip_leaf],
                        nullifiers_hex: vec![recip_nf_hex],
                        created_at: now_secs,
                        status: OutgoingTokenStatus::Unclaimed,
                        send_counter: rec.send_counter,
                        has_lock_descriptor: rec.recipient_lock_desc.is_some(),
                    },
                );
                self.state.prune_outgoing_tokens();
            }
        }
        self.state.pending_sends.remove(request_id);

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
            outgoing_id,
            swap: swap_resp,
        })
    }

    // -----------------------------------------------------------------------
    // Receiving (Mandatory Swap-on-Receipt for Bearer & P2PK `scashA...`)
    // -----------------------------------------------------------------------

    /// Claim a bearer or P2PK-locked `scashA...` token via mandatory swap-on-receipt
    /// into a fresh seed-derived HD note with encrypted recovery hint.
    ///
    /// Rejects already-claimed tokens by default so payment-settlement callers cannot
    /// accidentally accept a replayed token; use [`Self::receive_token_with_outcome`] when
    /// callers want typed `ReceiveOutcome { note, already_claimed_previously }` distinction.
    pub async fn receive_token(&mut self, raw_token: &str) -> ScrupleResult<(EcashNote, SwapResponse)> {
        self.receive_token_with_tip_context(raw_token, None).await
    }

    /// Claim a single `scashA...` token with optional Nostr tip metadata so only ONE
    /// authoritative Activity row (net amount + actual swap fee + sender + comment) is written (`P1-7`).
    pub async fn receive_token_with_tip_context(
        &mut self,
        raw_token: &str,
        tip_ctx: Option<TipActivityContext>,
    ) -> ScrupleResult<(EcashNote, SwapResponse)> {
        let (outcome, swap_opt) = self
            .receive_token_with_outcome_and_tip(raw_token, true, tip_ctx)
            .await?;
        if outcome.already_claimed_previously {
            return Err(ScrupleError::InvalidArgument(
                "token has already been claimed by this wallet".into(),
            ));
        }
        let swap = swap_opt.ok_or_else(|| {
            ScrupleError::InvalidResponse("swap response unavailable (recovered via restore)".into())
        })?;
        Ok((outcome.note, swap))
    }

    /// Claim a `scashA...` token returning typed [`ReceiveOutcome`] (distinguishing fresh swaps
    /// from idempotent replays) and explicit `bypass_soft_cap` control for bearer/settlement swaps.
    pub async fn receive_token_with_outcome(
        &mut self,
        raw_token: &str,
        bypass_soft_cap: bool,
    ) -> ScrupleResult<(ReceiveOutcome, Option<SwapResponse>)> {
        self.receive_token_with_outcome_and_tip(raw_token, bypass_soft_cap, None)
            .await
    }

    pub(crate) async fn receive_token_with_outcome_and_tip(
        &mut self,
        raw_token: &str,
        bypass_soft_cap: bool,
        tip_ctx: Option<TipActivityContext>,
    ) -> ScrupleResult<(ReceiveOutcome, Option<SwapResponse>)> {
        let stripped = strip_token_uri_prefix(raw_token);
        if let Ok(tok) = TokenV1::decode_string(stripped) {
            let distinct_trees: BTreeSet<u32> = tok.notes.iter().map(|n| n.tree_id).collect();
            if tok.notes.len() > MAX_SWAP_INPUTS || distinct_trees.len() > 1 {
                // Multi-note (>4) or multi-tree token: validate & deduplicate nullifiers across
                // the ENTIRE token BEFORE chunking so duplicate/replayed notes spanning chunks
                // can never slip past per-chunk checks or inflate settlement totals.
                let mut full_seen_nfs: BTreeSet<Hash32> = BTreeSet::new();
                let mut all_already_claimed = !tok.notes.is_empty();
                for cn in &tok.notes {
                    let lock_hash = match &cn.lock_desc {
                        Some(raw) => LockDescriptor::from_bytes(raw)?.lock_hash(),
                        None => BEARER_LOCK_HASH,
                    };
                    let note_id = compute_note_id(&cn.secret);
                    let cm = compute_commitment(
                        &tok.fed_id,
                        cn.tree_id,
                        cn.amount,
                        &lock_hash,
                        &note_id,
                    )?;
                    let nf = compute_nullifier(&tok.fed_id, cn.tree_id, &cm, &cn.secret);
                    if !full_seen_nfs.insert(nf) {
                        return Err(ScrupleError::InvalidArgument(
                            "duplicate note nullifier detected across multi-chunk incoming token"
                                .into(),
                        ));
                    }
                    if !self.state.claimed_nullifiers.contains(&hex::encode(nf)) {
                        all_already_claimed = false;
                    }
                }
                if all_already_claimed {
                    return Err(ScrupleError::InvalidArgument(
                        "token has already been claimed by this wallet".into(),
                    ));
                }

                let mut by_tree: BTreeMap<u32, Vec<CompactNote>> = BTreeMap::new();
                for n in tok.notes {
                    by_tree.entry(n.tree_id).or_default().push(n);
                }
                let mut last_outcome: Option<ReceiveOutcome> = None;
                let mut last_swap: Option<SwapResponse> = None;
                let mut fresh_claimed_total = 0u64;
                let mut any_fresh = false;
                let mut any_already_claimed = false;
                for (_tid, tree_notes) in by_tree {
                    for chunk in tree_notes.chunks(MAX_SWAP_INPUTS) {
                        let sub_tok = TokenV1 {
                            version: tok.version,
                            suite_id: tok.suite_id,
                            fed_id: tok.fed_id,
                            gateway_url: tok.gateway_url.clone(),
                            memo: tok.memo.clone(),
                            notes: chunk.to_vec(),
                        }
                        .encode_string()?;
                        let ctx_slice = tip_ctx.as_ref().map(std::slice::from_ref);
                        let (outcome, swap_opt) = self
                            .receive_tokens_internal(
                                &[sub_tok.as_str()],
                                ReceiveLockMode::Plain,
                                EcashTxKind::Receive,
                                bypass_soft_cap,
                                ctx_slice,
                            )
                            .await?;
                        if outcome.already_claimed_previously {
                            any_already_claimed = true;
                        } else {
                            any_fresh = true;
                            fresh_claimed_total =
                                fresh_claimed_total.saturating_add(outcome.total_received_grains);
                        }
                        last_outcome = Some(outcome);
                        if swap_opt.is_some() {
                            last_swap = swap_opt;
                        }
                    }
                }
                if let Some(mut outcome) = last_outcome {
                    // Never mutate `outcome.note.amount` (would corrupt amount vs commitment).
                    outcome.already_claimed_previously = !any_fresh;
                    outcome.total_received_grains = fresh_claimed_total;
                    outcome.partial_replay_detected = any_already_claimed && any_fresh;
                    return Ok((outcome, last_swap));
                }
            }
        }
        let ctx_slice = tip_ctx.as_ref().map(std::slice::from_ref);
        self.receive_tokens_internal(
            &[raw_token],
            ReceiveLockMode::Plain,
            EcashTxKind::Receive,
            bypass_soft_cap,
            ctx_slice,
        )
        .await
    }

    /// Batch-claim multiple `scashA...` tokens belonging to the same federation and tree
    /// (up to `MAX_SWAP_INPUTS = 4` total notes) in a single STARK swap proof.
    pub async fn receive_tokens_batch(
        &mut self,
        raw_tokens: &[String],
    ) -> ScrupleResult<(EcashNote, SwapResponse)> {
        self.receive_tokens_batch_with_tip_contexts(raw_tokens, None)
            .await
    }

    /// Batch-claim multiple `kind:9322` tip tokens in one STARK swap while writing one
    /// clean Activity row per tip (`P1-7`).
    pub async fn receive_tokens_batch_with_tip_contexts(
        &mut self,
        raw_tokens: &[String],
        tip_contexts: Option<&[TipActivityContext]>,
    ) -> ScrupleResult<(EcashNote, SwapResponse)> {
        let refs: Vec<&str> = raw_tokens.iter().map(String::as_str).collect();
        let (outcome, swap_opt) = self
            .receive_tokens_internal(
                &refs,
                ReceiveLockMode::Plain,
                EcashTxKind::Receive,
                true,
                tip_contexts,
            )
            .await?;
        if outcome.already_claimed_previously {
            return Err(ScrupleError::InvalidArgument(
                "token has already been claimed by this wallet".into(),
            ));
        }
        let swap = swap_opt.ok_or_else(|| {
            ScrupleError::InvalidResponse("swap response unavailable (recovered via restore)".into())
        })?;
        Ok((outcome.note, swap))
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
            .receive_tokens_internal(
                &[rec.token.as_str()],
                ReceiveLockMode::Plain,
                EcashTxKind::Reclaim,
                true,
                None,
            )
            .await
        {
            Ok((outcome, swap_opt)) => {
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
                let swap = swap_opt.unwrap_or_else(|| SwapResponse {
                    request_id: String::new(),
                    out_tree_id: outcome.note.tree_id,
                    leaf_indices: vec![outcome.note.leaf_index],
                    new_root: outcome.note.cached_anchor_root.unwrap_or([0u8; 32]),
                    epoch_id: 0,
                    epoch_timestamp: 0,
                    guardian_sigs: Vec::new(),
                });
                Ok((outcome.note, swap))
            }
            Err(err) => {
                if matches!(
                    &err,
                    ScrupleError::Api {
                        status: 409 | 410,
                        ..
                    } | ScrupleError::Api {
                        code: 4002 | 4010,
                        ..
                    }
                ) {
                    // M-2: Require >= M guardian quorum `/v1/checkstate` confirming Spent/Pruned
                    // before marking an outgoing token `Claimed`, preventing a single rogue
                    // guardian returning HTTP 409/410 or error 4002/4010 from hiding an unspent
                    // outgoing token.
                    let mut nfs: Vec<Hash32> = Vec::with_capacity(rec.nullifiers_hex.len());
                    for nf_hex in &rec.nullifiers_hex {
                        if let Ok(bytes) = hex::decode(nf_hex)
                            && let Ok(nf) = <[u8; 32]>::try_from(bytes)
                        {
                            nfs.push(nf);
                        }
                    }
                    let quorum_spent = !nfs.is_empty()
                        && nfs.len() == rec.nullifiers_hex.len()
                        && matches!(
                            self.checkstate_quorum_agreed(&rec.fed_id, rec.tree_id, &nfs, None)
                                .await,
                            Ok(states)
                                if states.len() == nfs.len()
                                    && states.iter().all(|st| matches!(
                                        st,
                                        Some(NullifierState::Spent | NullifierState::Pruned)
                                    ))
                        );
                    if quorum_spent {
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
                }
                Err(err)
            }
        }
    }

    /// Safely remove a settled (`Claimed` or `Reclaimed`) outgoing token record from Outbox
    /// history. Strictly refuses to dismiss `Unclaimed` records so senders cannot accidentally
    /// destroy the last local copy of an unredeemed bearer token (`M-4`).
    pub async fn dismiss_outgoing(&mut self, outgoing_id: &str) -> ScrupleResult<bool> {
        let Some(pos) = self
            .state
            .outgoing_tokens
            .iter()
            .position(|t| t.id == outgoing_id)
        else {
            return Ok(false);
        };
        if self.state.outgoing_tokens[pos].status == OutgoingTokenStatus::Unclaimed {
            return Err(ScrupleError::InvalidArgument(
                "cannot dismiss an unclaimed outgoing token; reclaim it first or wait until it is claimed"
                    .into(),
            ));
        }
        self.state.outgoing_tokens.remove(pos);
        self.save().await?;
        Ok(true)
    }

    /// Reclaim an expired P2PK-locked token (e.g., an unclaimed or failed tip) using
    /// `P2pkWitness::Refund` once attested federation `epoch_timestamp >= locktime`.
    pub async fn reclaim_expired_p2pk(
        &mut self,
        raw_token: &str,
    ) -> ScrupleResult<(EcashNote, SwapResponse)> {
        let stripped = strip_token_uri_prefix(raw_token).to_string();
        let (outcome, swap_opt) = self
            .receive_tokens_internal(
                &[raw_token],
                ReceiveLockMode::P2pkRefund,
                EcashTxKind::Reclaim,
                true,
                None,
            )
            .await?;
        let mut updated_outbox = false;
        for out in &mut self.state.outgoing_tokens {
            if out.status == OutgoingTokenStatus::Unclaimed
                && (out.token == stripped || out.token == raw_token)
            {
                out.status = OutgoingTokenStatus::Reclaimed;
                updated_outbox = true;
            }
        }
        if updated_outbox {
            self.state.prune_outgoing_tokens();
            let _ = self.save().await;
        }
        let swap = swap_opt.unwrap_or_else(|| SwapResponse {
            request_id: String::new(),
            out_tree_id: outcome.note.tree_id,
            leaf_indices: vec![outcome.note.leaf_index],
            new_root: outcome.note.cached_anchor_root.unwrap_or([0u8; 32]),
            epoch_id: 0,
            epoch_timestamp: 0,
            guardian_sigs: Vec::new(),
        });
        Ok((outcome.note, swap))
    }

    fn finalize_recovered_receive_state(
        &mut self,
        pending_rx_key: &str,
        legacy_rx_key: Option<&str>,
        pre_nullifiers: &[Hash32],
        activity_kind: EcashTxKind,
        note: &EcashNote,
        effective_out: u64,
    ) {
        self.state.pending_receives.remove(pending_rx_key);
        if let Some(lk) = legacy_rx_key {
            self.state.pending_receives.remove(lk);
        }
        let pre_nf_hex: Vec<String> = pre_nullifiers.iter().map(hex::encode).collect();
        for nf_hex in &pre_nf_hex {
            self.state.claimed_nullifiers.insert(nf_hex.clone());
        }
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
        let completed_at = self.clock.now_secs();
        self.state.completed_receives.insert(
            pending_rx_key.to_string(),
            CompletedReceiveEntry {
                note_id: note.id.clone(),
                amount_grains: effective_out,
                completed_at,
            },
        );
        self.state.prune_completed_receives();
    }

    fn finalize_already_spent_receive_state(
        &mut self,
        pending_rx_key: &str,
        legacy_rx_key: Option<&str>,
        pre_nullifiers: &[Hash32],
        activity_kind: EcashTxKind,
    ) {
        self.state.pending_receives.remove(pending_rx_key);
        if let Some(lk) = legacy_rx_key {
            self.state.pending_receives.remove(lk);
        }
        let pre_nf_hex: Vec<String> = pre_nullifiers.iter().map(hex::encode).collect();
        for nf_hex in &pre_nf_hex {
            self.state.claimed_nullifiers.insert(nf_hex.clone());
        }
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
    }

    pub(crate) async fn receive_tokens_internal(
        &mut self,
        raw_tokens: &[&str],
        lock_mode: ReceiveLockMode,
        activity_kind: EcashTxKind,
        bypass_soft_cap: bool,
        tip_contexts: Option<&[TipActivityContext]>,
    ) -> ScrupleResult<(ReceiveOutcome, Option<SwapResponse>)> {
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

        // C8 Gate 1 (Preimage-Reveal Safety): HTLC claim MUST contain exactly 1 note in 1 token
        // so an attacker cannot bundle an underpaid HTLC with decoy notes to leak the preimage!
        if matches!(lock_mode, ReceiveLockMode::HtlcClaim(_))
            && (decoded_tokens.len() != 1 || all_notes.len() != 1)
        {
            return Err(ScrupleError::Htlc(format!(
                "refusing to reveal HTLC preimage: HTLC claim requires exactly 1 note, got {}",
                all_notes.len()
            )));
        }

        // Track parsed input locks so refund/claim locktimes are strictly verified against
        // ML-DSA-65 attested `synced_root.epoch_timestamp` after sync!
        enum LockSpendKind {
            P2pkReceiver,
            P2pkRefund { locktime: u64 },
            HtlcClaim {
                preimage: Hash32,
                locktime: u64,
                is_sha256: bool,
            },
            HtlcRefund {
                locktime: u64,
                is_sha256: bool,
            },
        }
        struct ParsedLockInput {
            input_index: usize,
            descriptor: LockDescriptor,
            sk: Zeroizing<Vec<u8>>,
            kind: LockSpendKind,
        }
        let mut parsed_locks: Vec<ParsedLockInput> = Vec::new();
        let mut note_lock_hashes = Vec::with_capacity(all_notes.len());
        let mut pre_nullifiers = Vec::with_capacity(all_notes.len());
        let mut seen_nfs = BTreeSet::new();
        let mut total_in = 0u64;

        for (idx, cn) in all_notes.iter().enumerate() {
            let lock_hash = match &cn.lock_desc {
                Some(raw) => {
                    let desc = LockDescriptor::from_bytes(raw)?;
                    match (&desc, lock_mode) {
                        (LockDescriptor::P2pk(p), ReceiveLockMode::Plain) => {
                            let sk = self.find_user_lock_sk(&p.receiver_pk).ok_or_else(|| {
                                ScrupleError::Crypto(
                                    "P2PK token receiver_pk does not match this wallet's lock key"
                                        .into(),
                                )
                            })?;
                            parsed_locks.push(ParsedLockInput {
                                input_index: idx,
                                descriptor: desc.clone(),
                                sk,
                                kind: LockSpendKind::P2pkReceiver,
                            });
                        }
                        (LockDescriptor::P2pk(p), ReceiveLockMode::P2pkRefund) => {
                            if let Some(sk) = self.find_user_lock_sk(&p.receiver_pk) {
                                parsed_locks.push(ParsedLockInput {
                                    input_index: idx,
                                    descriptor: desc.clone(),
                                    sk,
                                    kind: LockSpendKind::P2pkReceiver,
                                });
                            } else if let Some(sk) = self.find_user_lock_sk(&p.refund_pk) {
                                if p.locktime == 0 {
                                    return Err(ScrupleError::InvalidArgument(
                                        "P2PK token has no refund locktime (locktime == 0)".into(),
                                    ));
                                }
                                parsed_locks.push(ParsedLockInput {
                                    input_index: idx,
                                    descriptor: desc.clone(),
                                    sk,
                                    kind: LockSpendKind::P2pkRefund {
                                        locktime: p.locktime,
                                    },
                                });
                            } else {
                                return Err(ScrupleError::Crypto(
                                    "P2PK token does not match this wallet's lock or refund keys"
                                        .into(),
                                ));
                            }
                        }
                        (LockDescriptor::Htlc(h), ReceiveLockMode::HtlcClaim(preimage)) => {
                            // C8 Gate 2: preimage digest match + stored HtlcSecretRecord amount & fed_id match!
                            if compute_htlc_digest(&preimage) != h.htlc_digest {
                                return Err(ScrupleError::Htlc(
                                    "refusing to reveal HTLC preimage: supplied preimage does not match HTLC digest"
                                        .into(),
                                ));
                            }
                            let digest_hex = hex::encode(h.htlc_digest);
                            if let Some(secret_rec) = self.state.htlc_secrets.get(&digest_hex) {
                                if cn.amount < secret_rec.amount_grains {
                                    return Err(ScrupleError::Htlc(format!(
                                        "refusing to reveal HTLC preimage: note amount {} < expected invoice amount {}",
                                        cn.amount, secret_rec.amount_grains
                                    )));
                                }
                                if let Some(ref exp_fed) = secret_rec.fed_id_hex
                                    && !exp_fed.eq_ignore_ascii_case(&fed_key)
                                {
                                    return Err(ScrupleError::Htlc(format!(
                                        "refusing to reveal HTLC preimage: token federation {fed_key} does not match invoice federation {exp_fed}"
                                    )));
                                }
                            }
                            // C8 Gate 3: receiver_pk MUST match one of this wallet's owned SQIsign lock keys!
                            let sk = self.find_user_lock_sk(&h.receiver_pk).ok_or_else(|| {
                                ScrupleError::Htlc(
                                    "refusing to reveal HTLC preimage: HTLC receiver_pk does not match this wallet's SQIsign key"
                                        .into(),
                                )
                            })?;
                            parsed_locks.push(ParsedLockInput {
                                input_index: idx,
                                descriptor: desc.clone(),
                                sk,
                                kind: LockSpendKind::HtlcClaim {
                                    preimage,
                                    locktime: h.locktime,
                                    is_sha256: false,
                                },
                            });
                        }
                        (LockDescriptor::HtlcSha256(h), ReceiveLockMode::HtlcClaim(preimage)) => {
                            // C8 Gate 2 (SHA-256 HTLC 0x03): domain-separated SHA-256 digest match +
                            // stored HtlcSecretRecord amount & fed_id match!
                            if compute_htlc_sha256_digest(&preimage) != h.htlc_digest {
                                return Err(ScrupleError::Htlc(
                                    "refusing to reveal HTLC preimage: supplied preimage does not match SHA-256 HTLC digest"
                                        .into(),
                                ));
                            }
                            let digest_hex = hex::encode(h.htlc_digest);
                            if let Some(secret_rec) = self.state.htlc_secrets.get(&digest_hex) {
                                if cn.amount < secret_rec.amount_grains {
                                    return Err(ScrupleError::Htlc(format!(
                                        "refusing to reveal HTLC preimage: note amount {} < expected invoice amount {}",
                                        cn.amount, secret_rec.amount_grains
                                    )));
                                }
                                if let Some(ref exp_fed) = secret_rec.fed_id_hex
                                    && !exp_fed.eq_ignore_ascii_case(&fed_key)
                                {
                                    return Err(ScrupleError::Htlc(format!(
                                        "refusing to reveal HTLC preimage: token federation {fed_key} does not match invoice federation {exp_fed}"
                                    )));
                                }
                            }
                            // C8 Gate 3: receiver_pk MUST match one of this wallet's owned SQIsign lock keys!
                            let sk = self.find_user_lock_sk(&h.receiver_pk).ok_or_else(|| {
                                ScrupleError::Htlc(
                                    "refusing to reveal HTLC preimage: HTLC receiver_pk does not match this wallet's SQIsign key"
                                        .into(),
                                )
                            })?;
                            parsed_locks.push(ParsedLockInput {
                                input_index: idx,
                                descriptor: desc.clone(),
                                sk,
                                kind: LockSpendKind::HtlcClaim {
                                    preimage,
                                    locktime: h.locktime,
                                    is_sha256: true,
                                },
                            });
                        }
                        (LockDescriptor::Htlc(h), ReceiveLockMode::HtlcRefund) => {
                            let sk = self.find_user_lock_sk(&h.refund_pk).ok_or_else(|| {
                                ScrupleError::Htlc(
                                    "HTLC refund_pk does not match this wallet's SQIsign key"
                                        .into(),
                                )
                            })?;
                            if h.locktime == 0 {
                                return Err(ScrupleError::Htlc(
                                    "HTLC note has no refund locktime (locktime == 0)".into(),
                                ));
                            }
                            parsed_locks.push(ParsedLockInput {
                                input_index: idx,
                                descriptor: desc.clone(),
                                sk,
                                kind: LockSpendKind::HtlcRefund {
                                    locktime: h.locktime,
                                    is_sha256: false,
                                },
                            });
                        }
                        (LockDescriptor::HtlcSha256(h), ReceiveLockMode::HtlcRefund) => {
                            let sk = self.find_user_lock_sk(&h.refund_pk).ok_or_else(|| {
                                ScrupleError::Htlc(
                                    "HTLC refund_pk does not match this wallet's SQIsign key"
                                        .into(),
                                )
                            })?;
                            if h.locktime == 0 {
                                return Err(ScrupleError::Htlc(
                                    "HTLC note has no refund locktime (locktime == 0)".into(),
                                ));
                            }
                            parsed_locks.push(ParsedLockInput {
                                input_index: idx,
                                descriptor: desc.clone(),
                                sk,
                                kind: LockSpendKind::HtlcRefund {
                                    locktime: h.locktime,
                                    is_sha256: true,
                                },
                            });
                        }
                        (LockDescriptor::Htlc(_) | LockDescriptor::HtlcSha256(_), _) => {
                            return Err(ScrupleError::Htlc(
                                "HTLC-locked eCash cannot be claimed via plain receive(); use htlc_claim() or htlc_refund()"
                                    .into(),
                            ));
                        }
                        (LockDescriptor::P2pk(_), ReceiveLockMode::HtlcClaim(_)) => {
                            return Err(ScrupleError::Htlc(
                                "htlc_claim requires an HTLC-locked note".into(),
                            ));
                        }
                        (LockDescriptor::P2pk(_), ReceiveLockMode::HtlcRefund) => {
                            return Err(ScrupleError::Htlc(
                                "htlc_refund requires an HTLC-locked note".into(),
                            ));
                        }
                    }
                    desc.lock_hash()
                }
                None => {
                    if matches!(
                        lock_mode,
                        ReceiveLockMode::HtlcClaim(_) | ReceiveLockMode::HtlcRefund
                    ) {
                        return Err(ScrupleError::Htlc(
                            "HTLC claim/refund requires an HTLC-locked note (got bearer note)"
                                .into(),
                        ));
                    }
                    BEARER_LOCK_HASH
                }
            };
            let note_id = compute_note_id(&cn.secret);
            let cm = compute_commitment(&fed_id, in_tree_id, cn.amount, &lock_hash, &note_id)?;
            let nf = compute_nullifier(&fed_id, in_tree_id, &cm, &cn.secret);
            if !seen_nfs.insert(nf) {
                return Err(ScrupleError::InvalidArgument(
                    "duplicate note nullifier detected within incoming token".into(),
                ));
            }
            total_in = total_in
                .checked_add(cn.amount)
                .ok_or_else(|| ScrupleError::InvalidArgument("token amount overflow".into()))?;
            note_lock_hashes.push(lock_hash);
            pre_nullifiers.push(nf);
        }

        let pending_rx_key = compute_pending_rx_key(&fed_key, in_tree_id, &pre_nullifiers);
        let legacy_rx_key = (raw_tokens.len() == 1 && pre_nullifiers.len() == 1)
            .then(|| format!("{fed_key}:{in_tree_id}:{}", hex::encode(pre_nullifiers[0])));

        // Check completed_receives replay cache (both new full-set key and legacy key).
        let completed_entry = self
            .state
            .completed_receives
            .get(&pending_rx_key)
            .or_else(|| {
                legacy_rx_key
                    .as_ref()
                    .and_then(|k| self.state.completed_receives.get(k))
            })
            .cloned();
        if let Some(entry) = completed_entry {
            if let Some(existing_note) = self
                .state
                .notes
                .iter()
                .find(|n| n.id == entry.note_id)
                .cloned()
            {
                return Ok((
                    ReceiveOutcome {
                        note: existing_note,
                        already_claimed_previously: true,
                        total_received_grains: 0,
                        partial_replay_detected: false,
                    },
                    None,
                ));
            }
            return Err(ScrupleError::InvalidArgument(
                "token has already been claimed by this wallet".into(),
            ));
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

        // Check existing WAL record BEFORE C8 Gates 4/5 & locktime checks (`P1-26`):
        // if an earlier `htlc_claim`, `htlc_refund`, `reclaim_expired_p2pk`, or plain receive
        // crashed after `/v1/swap` committed, the input nullifier is now `Spent`, which would
        // otherwise trip Gate 5 or fail expiry checks and permanently wedge `pending_receives`.
        // Probing `/v1/restore` here recovers our HD output with ZERO preimage reveal.
        let existing_prev = self
            .state
            .pending_receives
            .get(&pending_rx_key)
            .cloned()
            .or_else(|| {
                legacy_rx_key
                    .as_ref()
                    .and_then(|k| self.state.pending_receives.get(k).cloned())
            });
        if let Some(ref prev) = existing_prev
            && let Ok(states) = self
                .checkstate_quorum_agreed(&fed_id, in_tree_id, &pre_nullifiers, None)
                .await
            && states
                .iter()
                .any(|st| matches!(st, Some(NullifierState::Spent | NullifierState::Pruned)))
        {
            let prev_derived =
                self.derive_hd_output(&fed_id, prev.out_tree_id, prev.hd_counter, prev.out_amount)?;
            match self
                .reconcile_hd_output_via_restore(
                    &fed_id,
                    prev.out_tree_id,
                    prev.hd_counter,
                    prev.out_amount,
                    &prev_derived.secret,
                    &prev_derived.commitment,
                )
                .await?
            {
                HdRestoreOutcome::Recovered(note) => {
                    let note = *note;
                    self.finalize_recovered_receive_state(
                        &pending_rx_key,
                        legacy_rx_key.as_deref(),
                        &pre_nullifiers,
                        activity_kind,
                        &note,
                        prev.out_amount,
                    );
                    self.save().await?;
                    return Ok((
                        ReceiveOutcome {
                            total_received_grains: note.amount,
                            note,
                            already_claimed_previously: false,
                            partial_replay_detected: false,
                        },
                        None,
                    ));
                }
                HdRestoreOutcome::AlreadySpent => {
                    self.finalize_already_spent_receive_state(
                        &pending_rx_key,
                        legacy_rx_key.as_deref(),
                        &pre_nullifiers,
                        activity_kind,
                    );
                    self.save().await?;
                    return Err(ScrupleError::InvalidArgument(
                        "token has already been claimed and spent by this wallet".into(),
                    ));
                }
                HdRestoreOutcome::NotFound => {
                    if states
                        .iter()
                        .all(|st| matches!(st, Some(NullifierState::Spent | NullifierState::Pruned)))
                    {
                        self.state.pending_receives.remove(&pending_rx_key);
                        if let Some(ref lk) = legacy_rx_key {
                            self.state.pending_receives.remove(lk);
                        }
                        let _ = self.save().await;
                        return Err(ScrupleError::Api {
                            status: 409,
                            code: 4002,
                            detail: "incoming token was already spent before our swap committed"
                                .into(),
                        });
                    }
                }
            }
        }

        // Validate locktimes strictly against ML-DSA-65 attested `synced_root.epoch_timestamp`,
        // AND enforce C8 Gates 4 & 5 for HTLC claims BEFORE revealing the preimage!
        for pl in &parsed_locks {
            match &pl.kind {
                LockSpendKind::P2pkReceiver => {}
                LockSpendKind::P2pkRefund { locktime } => {
                    if synced_root.epoch_timestamp < *locktime {
                        return Err(ScrupleError::InvalidArgument(format!(
                            "P2PK refund locktime ({locktime}) has not elapsed against attested federation epoch time ({})",
                            synced_root.epoch_timestamp
                        )));
                    }
                }
                LockSpendKind::HtlcClaim { locktime, .. } => {
                    // C8 Gate 4: Exact attested-epoch boundary — `locktime == 0 || attested_ts < locktime`!
                    if *locktime > 0 && synced_root.epoch_timestamp >= *locktime {
                        return Err(ScrupleError::Htlc(format!(
                            "refusing to reveal HTLC preimage: locktime {locktime} already expired at attested epoch_timestamp {}",
                            synced_root.epoch_timestamp
                        )));
                    }
                    // C8 Gate 5: Quorum `/v1/checkstate == UNSPENT` BEFORE revealing preimage!
                    let states = self
                        .checkstate_quorum_agreed(&fed_id, in_tree_id, &pre_nullifiers[..1], None)
                        .await?;
                    if states.first().copied().flatten() != Some(NullifierState::Unspent) {
                        return Err(ScrupleError::Htlc(
                            "refusing to reveal HTLC preimage: note is not UNSPENT across guardian quorum"
                                .into(),
                        ));
                    }
                }
                LockSpendKind::HtlcRefund { locktime, .. } => {
                    if synced_root.epoch_timestamp < *locktime {
                        return Err(ScrupleError::Htlc(format!(
                            "HTLC locktime {locktime} not yet reached at attested epoch_timestamp {}",
                            synced_root.epoch_timestamp
                        )));
                    }
                }
            }
        }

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
        if !bypass_soft_cap && activity_kind != EcashTxKind::Reclaim {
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

        // Persist canonical re-encoded `TokenV1` for single AND batched receives so crashed
        // batch claims are 100% recoverable via `recover_pending()`.
        let stored_token_str = if raw_tokens.len() == 1 {
            stripped_tokens[0].to_string()
        } else {
            TokenV1 {
                version: TOKEN_VERSION_V1,
                suite_id: decoded_tokens[0].suite_id,
                fed_id,
                gateway_url: decoded_tokens[0].gateway_url.clone(),
                memo: decoded_tokens[0].memo.clone(),
                notes: all_notes.clone(),
            }
            .encode_string()
            .unwrap_or_default()
        };

        // Tree-rotation WAL recovery: if a persisted uncommitted receive targeted a now-retired
        // tree, verify inputs are still UNSPENT via quorum checkstate and re-allocate onto `active_tree_id`.
        let persisted_mode = match lock_mode {
            ReceiveLockMode::Plain => PendingReceiveMode::Plain,
            ReceiveLockMode::HtlcClaim(preimage) => PendingReceiveMode::HtlcClaim { preimage },
            ReceiveLockMode::HtlcRefund => PendingReceiveMode::Refund,
            ReceiveLockMode::P2pkRefund => PendingReceiveMode::P2pkRefund,
        };
        let should_reallocate_tree = if let Some(ref prev) = existing_prev
            && prev.out_tree_id != info.trees.active_tree_id
        {
            match self
                .checkstate_quorum_agreed(&fed_id, in_tree_id, &pre_nullifiers, None)
                .await
            {
                Ok(states) => states
                    .iter()
                    .all(|st| matches!(st, Some(NullifierState::Unspent))),
                Err(_) => false,
            }
        } else {
            false
        };

        let (
            out_tree_id,
            rx_counter,
            request_id,
            effective_fee,
            effective_out,
            persisted_hints,
            persisted_bind,
        ) = if let Some(prev) = existing_prev.filter(|_| !should_reallocate_tree) {
            if prev.mode != persisted_mode {
                if let Some(slot) = self.state.pending_receives.get_mut(&pending_rx_key) {
                    slot.mode = persisted_mode;
                }
                self.save().await?;
            }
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
            let req_id =
                derive_receive_request_id(&self.master_seed, &fed_id, out_tid, counter, &pre_nullifiers[0]);
            let derived = self.derive_hd_output(&fed_id, out_tid, counter, out_amount)?;
            let hints = vec![derived.recovery_hint];
            let bind = compute_swap_bind_digest(&req_id, &hints);
            if let Some(ref lk) = legacy_rx_key {
                self.state.pending_receives.remove(lk);
            }
            self.state.pending_receives.insert(
                pending_rx_key.clone(),
                PendingReceiveRecord {
                    out_tree_id: out_tid,
                    hd_counter: counter,
                    request_id: req_id.clone(),
                    token_str: stored_token_str,
                    raw_notes: all_notes.iter().map(PersistedCompactNote::from).collect(),
                    fee_grains: swap_fee,
                    out_amount,
                    out_commitments: vec![derived.commitment],
                    bind_digest: Some(bind),
                    recovery_hints: hints.clone(),
                    mode: persisted_mode,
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
            for pl in parsed_locks {
                let sig = sign_message(&pl.sk, &spend_digest)?;
                let witness = match pl.kind {
                    LockSpendKind::P2pkReceiver => LockWitness::P2pk(P2pkWitness::Receiver { sig }),
                    LockSpendKind::P2pkRefund { .. } => {
                        LockWitness::P2pk(P2pkWitness::Refund { sig })
                    }
                    LockSpendKind::HtlcClaim {
                        preimage,
                        is_sha256,
                        ..
                    } => {
                        if is_sha256 {
                            LockWitness::HtlcSha256(HtlcWitness::Claim { preimage, sig })
                        } else {
                            LockWitness::Htlc(HtlcWitness::Claim { preimage, sig })
                        }
                    }
                    LockSpendKind::HtlcRefund { is_sha256, .. } => {
                        if is_sha256 {
                            LockWitness::HtlcSha256(HtlcWitness::Refund { sig })
                        } else {
                            LockWitness::Htlc(HtlcWitness::Refund { sig })
                        }
                    }
                };
                lock_witnesses.push(LockAuthorization {
                    input_index: pl.input_index,
                    descriptor: pl.descriptor,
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
                // Reconcile 409 / 4002 conflicts via quorum checkstate + targeted `/v1/restore`:
                // if our own HD output committed before a crash and the server's idempotency cache
                // expired, recover our note cleanly instead of silently deleting `pending_receives`!
                if matches!(
                    &err,
                    ScrupleError::Api { status: 409, .. } | ScrupleError::Api { code: 4002, .. }
                ) && let Ok(states) = self
                    .checkstate_quorum_agreed(&fed_id, in_tree_id, &pre_nullifiers, None)
                    .await
                    && states
                        .iter()
                        .any(|st| matches!(st, Some(NullifierState::Spent | NullifierState::Pruned)))
                {
                    match self
                        .reconcile_hd_output_via_restore(
                            &fed_id,
                            out_tree_id,
                            rx_counter,
                            effective_out,
                            &derived.secret,
                            &derived.commitment,
                        )
                        .await?
                    {
                        HdRestoreOutcome::Recovered(note) => {
                            let note = *note;
                            self.finalize_recovered_receive_state(
                                &pending_rx_key,
                                legacy_rx_key.as_deref(),
                                &pre_nullifiers,
                                activity_kind,
                                &note,
                                effective_out,
                            );
                            self.save().await?;
                            return Ok((
                                ReceiveOutcome {
                                    total_received_grains: note.amount,
                                    note,
                                    already_claimed_previously: false,
                                    partial_replay_detected: false,
                                },
                                None,
                            ));
                        }
                        HdRestoreOutcome::AlreadySpent => {
                            self.finalize_already_spent_receive_state(
                                &pending_rx_key,
                                legacy_rx_key.as_deref(),
                                &pre_nullifiers,
                                activity_kind,
                            );
                            self.save().await?;
                            return Err(ScrupleError::InvalidArgument(
                                "token has already been claimed and spent by this wallet".into(),
                            ));
                        }
                        HdRestoreOutcome::NotFound => {
                            if states.iter().all(|st| {
                                matches!(st, Some(NullifierState::Spent | NullifierState::Pruned))
                            }) {
                                self.state.pending_receives.remove(&pending_rx_key);
                                if let Some(ref lk) = legacy_rx_key {
                                    self.state.pending_receives.remove(lk);
                                }
                                let _ = self.save().await;
                            }
                        }
                    }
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
        if let Some(ref lk) = legacy_rx_key {
            self.state.pending_receives.remove(lk);
        }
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

        if let Some(ctxs) = tip_contexts
            && !ctxs.is_empty()
        {
            // Write ONE authoritative Activity row per claimed Nostr tip (net amount after swap fee,
            // actual swap fee, sender pubkey, and tip comment) — never duplicate `rx:` + `tip_rx:` (`P1-7`).
            if ctxs.len() == 1 {
                let ctx = &ctxs[0];
                self.state.push_tx_history_dedup(EcashTxRecord {
                    id: format!("tip_rx:{}", ctx.event_id),
                    kind: EcashTxKind::Receive,
                    fed_id_hex: fed_key,
                    amount_grains: effective_out,
                    fee_grains: effective_fee,
                    timestamp: if ctx.created_at > 0 { ctx.created_at } else { completed_at },
                    memo: if ctx.comment.trim().is_empty() {
                        "Incoming Scruple tip".to_string()
                    } else {
                        ctx.comment.clone()
                    },
                    reference: Some(ctx.event_id.clone()),
                    counterparty_pubkey: Some(ctx.sender_pubkey.clone()),
                });
            } else {
                for (idx, ctx) in ctxs.iter().enumerate() {
                    let tok_gross: u64 = decoded_tokens
                        .get(idx)
                        .map(|t| t.notes.iter().map(|n| n.amount).sum())
                        .unwrap_or(0);
                    let row_fee = if idx == 0 { effective_fee } else { 0 };
                    let row_net = tok_gross.saturating_sub(row_fee);
                    self.state.push_tx_history_dedup(EcashTxRecord {
                        id: format!("tip_rx:{}", ctx.event_id),
                        kind: EcashTxKind::Receive,
                        fed_id_hex: fed_key.clone(),
                        amount_grains: row_net,
                        fee_grains: row_fee,
                        timestamp: if ctx.created_at > 0 { ctx.created_at } else { completed_at },
                        memo: if ctx.comment.trim().is_empty() {
                            "Incoming Scruple tip".to_string()
                        } else {
                            ctx.comment.clone()
                        },
                        reference: Some(ctx.event_id.clone()),
                        counterparty_pubkey: Some(ctx.sender_pubkey.clone()),
                    });
                }
            }
        } else {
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
        }
        self.save().await?;
        Ok((
            ReceiveOutcome {
                total_received_grains: note.amount,
                note,
                already_claimed_previously: false,
                partial_replay_detected: false,
            },
            Some(swap_resp),
        ))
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
        self.recover_pending_with_options(&RecoveryOptions::default())
            .await
    }

    /// Single authoritative crash-recovery state machine for sends, mints, receives, and melts
    /// with optional quote-skip / active-watch filters.
    pub async fn recover_pending_with_options(
        &mut self,
        opts: &RecoveryOptions,
    ) -> ScrupleResult<RecoverySummary> {
        let mut summary = RecoverySummary::default();
        let now_secs = self.clock.now_secs();

        // 1. Resume pending sends, reconciling 400/409/4002 via quorum checkstate + targeted restore.
        let send_ids: Vec<String> = self.state.pending_sends.keys().cloned().collect();
        for req_id in send_ids {
            match self.resume_pending_send(&req_id).await {
                Ok(res) => summary.recovered_sends.push(res),
                Err(e) => {
                    if matches!(
                        &e,
                        ScrupleError::Api { status: 400 | 409, .. }
                            | ScrupleError::Api { code: 4002, .. }
                    ) && let Some(rec) = self.state.pending_sends.get(&req_id).cloned()
                        && let Ok(states) = self
                            .checkstate_quorum_agreed(
                                &rec.fed_id,
                                rec.in_tree_id,
                                &rec.input_nullifiers,
                                None,
                            )
                            .await
                        && !states.is_empty()
                    {
                        if states
                            .iter()
                            .all(|st| matches!(st, Some(NullifierState::Unspent)))
                        {
                            self.set_notes_state(&rec.input_note_ids, EcashNoteState::Unspent);
                            self.state.pending_sends.remove(&req_id);
                            continue;
                        }
                        if states
                            .iter()
                            .all(|st| matches!(st, Some(NullifierState::Spent | NullifierState::Pruned)))
                        {
                            // Inputs were spent before crash and idempotency cache expired:
                            // recover BOTH our HD change output and any unclaimed outgoing
                            // bearer, HTLC, or P2PK token via targeted `/v1/restore` probes (`P0-12`).
                            let mut restore_ok = true;
                            let mut change_committed = false;
                            if let Some(cc) = rec.change_counter
                                && rec.change_amount > 0
                                && let Ok(derived) = self.derive_hd_output(
                                    &rec.fed_id,
                                    rec.out_tree_id,
                                    cc,
                                    rec.change_amount,
                                )
                            {
                                match self
                                    .reconcile_hd_output_via_restore(
                                        &rec.fed_id,
                                        rec.out_tree_id,
                                        cc,
                                        rec.change_amount,
                                        &derived.secret,
                                        &derived.commitment,
                                    )
                                    .await
                                {
                                    Ok(
                                        HdRestoreOutcome::Recovered(_)
                                        | HdRestoreOutcome::AlreadySpent,
                                    ) => {
                                        change_committed = true;
                                    }
                                    Ok(HdRestoreOutcome::NotFound) => {}
                                    Err(re) => {
                                        restore_ok = false;
                                        summary
                                            .errors
                                            .push(format!("send {req_id} change restore: {re}"));
                                    }
                                }
                            }
                            if !rec.is_migration
                                && !rec.is_consolidation
                                && rec.recipient_amount > 0
                            {
                                let lock_hash_res = match &rec.recipient_lock_desc {
                                    Some(bytes) => {
                                        LockDescriptor::from_bytes(bytes).map(|d| d.lock_hash())
                                    }
                                    None => Ok(BEARER_LOCK_HASH),
                                };
                                match lock_hash_res {
                                    Ok(recip_lock_hash) => {
                                        if let Ok(recip_cm) = compute_commitment(
                                            &rec.fed_id,
                                            rec.out_tree_id,
                                            rec.recipient_amount,
                                            &recip_lock_hash,
                                            &compute_note_id(&rec.recipient_secret),
                                        ) {
                                            let has_recip_hint = if rec.change_counter.is_some()
                                                && rec.change_amount > 0
                                            {
                                                rec.recovery_hints.len() >= 2
                                            } else {
                                                !rec.recovery_hints.is_empty()
                                            };
                                            match self
                                                .reconcile_outgoing_send_via_restore(
                                                    &rec.fed_id,
                                                    rec.out_tree_id,
                                                    rec.send_counter,
                                                    rec.recipient_amount,
                                                    rec.fee_grains,
                                                    &rec.recipient_secret,
                                                    &recip_lock_hash,
                                                    rec.recipient_lock_desc.as_deref(),
                                                    &recip_cm,
                                                    &rec.memo,
                                                    &rec.gateway_url,
                                                    rec.suite_id,
                                                )
                                                .await
                                            {
                                                Ok(
                                                    OutgoingRestoreOutcome::Recovered
                                                    | OutgoingRestoreOutcome::AlreadySpent,
                                                ) => {}
                                                Ok(OutgoingRestoreOutcome::NotFound) => {
                                                    if change_committed
                                                        || (rec.recipient_lock_desc.is_some()
                                                            && !has_recip_hint)
                                                    {
                                                        // Keep `pending_sends` intact rather than
                                                        // destroying `recipient_secret` /
                                                        // `recipient_lock_desc` when our swap
                                                        // committed (or lacked a restore hint).
                                                        restore_ok = false;
                                                        summary.errors.push(format!(
                                                            "send {req_id} outgoing restore: recipient output not found on federation; preserving pending send WAL"
                                                        ));
                                                    }
                                                }
                                                Err(re) => {
                                                    restore_ok = false;
                                                    summary.errors.push(format!(
                                                        "send {req_id} outgoing restore: {re}"
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                    Err(le) => {
                                        restore_ok = false;
                                        summary.errors.push(format!(
                                            "send {req_id} invalid recipient_lock_desc: {le}"
                                        ));
                                    }
                                }
                            }
                            if restore_ok {
                                self.set_notes_state(&rec.input_note_ids, EcashNoteState::Spent);
                                self.state.pending_sends.remove(&req_id);
                                continue;
                            }
                        } else {
                            // `P2-28`: Mixed-state partial nullifier conflict on a multi-input
                            // `PendingSend` (e.g., sibling device spent one input while others
                            // remain `Unspent`). An atomic multi-input swap could never have
                            // committed partially, so reconcile each note individually.
                            let all_resolved = states.len() == rec.input_note_ids.len()
                                && states.iter().all(|st| {
                                    matches!(
                                        st,
                                        Some(
                                            NullifierState::Unspent
                                                | NullifierState::Spent
                                                | NullifierState::Pruned
                                        )
                                    )
                                });
                            let any_spent = states.iter().any(|st| {
                                matches!(st, Some(NullifierState::Spent | NullifierState::Pruned))
                            });
                            let any_unspent = states
                                .iter()
                                .any(|st| matches!(st, Some(NullifierState::Unspent)));
                            if all_resolved && any_spent && any_unspent {
                                for (note_id, st) in rec.input_note_ids.iter().zip(states.iter()) {
                                    if let Some(note) =
                                        self.state.notes.iter_mut().find(|n| n.id == *note_id)
                                    {
                                        match st {
                                            Some(
                                                NullifierState::Spent | NullifierState::Pruned,
                                            ) => {
                                                note.state = EcashNoteState::Spent;
                                            }
                                            Some(NullifierState::Unspent) => {
                                                note.state = EcashNoteState::Unspent;
                                            }
                                            _ => unreachable!("all_resolved verified every input"),
                                        }
                                    }
                                }
                                self.state.pending_sends.remove(&req_id);
                                continue;
                            }
                        }
                    }
                    summary.errors.push(format!("send {req_id}: {e}"));
                }
            }
        }

        // 2. Poll & claim pending mint quotes (respecting skip/active-watch filters).
        let mint_ids: Vec<(Hash32, String)> = self
            .state
            .pending_mint_quotes
            .values()
            .map(|pq| (pq.fed_id, pq.quote.quote_id.clone()))
            .collect();
        for (fed_id, qid) in mint_ids {
            if opts.skip_mint_quote_ids.contains(&qid) {
                continue;
            }
            if let Some(ref active) = opts.active_watch_quote_ids
                && !active.contains(&qid)
            {
                continue;
            }
            let had_allocated_counter = self
                .state
                .pending_mint_quotes
                .get(&qid)
                .and_then(|pq| pq.allocated_counter)
                .is_some();
            match self.poll_mint_quote(&fed_id, &qid).await {
                Ok(q) if q.state == MintQuoteState::Paid => {
                    match self.claim_mint_quote(&fed_id, &qid).await {
                        Ok((note, _)) => {
                            summary.recovered_mints.push(qid.clone());
                            summary.recovered_mint_amounts.push((qid, note.amount));
                        }
                        Err(e) => {
                            summary.errors.push(format!("mint {qid}: {e}"));
                            summary
                                .blocked_mint_failures
                                .push((qid, hex::encode(fed_id), e));
                        }
                    }
                }
                Ok(q) if q.state == MintQuoteState::Issued => {
                    if had_allocated_counter {
                        match self.claim_mint_quote(&fed_id, &qid).await {
                            Ok((note, _)) => {
                                summary.recovered_mints.push(qid.clone());
                                summary.recovered_mint_amounts.push((qid, note.amount));
                            }
                            Err(e) => {
                                summary.errors.push(format!("mint reissue {qid}: {e}"));
                                summary
                                    .blocked_mint_failures
                                    .push((qid, hex::encode(fed_id), e));
                            }
                        }
                    } else {
                        self.state.pending_mint_quotes.remove(&qid);
                    }
                }
                Ok(q) if q.state == MintQuoteState::Expired => {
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

        // 2b. Poll `recent_issued_mint_quotes` for supplemental top-up / auto-split `_ext_` quotes
        // (`P1-1`), pruning entries past `monitor_until_unix` or quorum `404`.
        let issued_refs: Vec<IssuedMintQuoteRef> = self
            .state
            .recent_issued_mint_quotes
            .values()
            .cloned()
            .collect();
        for iref in issued_refs {
            let Ok(fed_rec) = self.federation_rec(&iref.fed_id).cloned() else {
                self.state.recent_issued_mint_quotes.remove(&iref.quote_id);
                continue;
            };
            let attested_ts = fed_rec.last_attested_epoch_timestamp.max(now_secs);
            if iref.monitor_until_unix > 0 && attested_ts > iref.monitor_until_unix {
                self.state.recent_issued_mint_quotes.remove(&iref.quote_id);
                continue;
            }
            match self
                .fetch_verified_mint_quote_quorum(&fed_rec, &iref.quote_id)
                .await
            {
                Ok(parent_q) => {
                    for extra_qid in parent_q.additional_quote_ids {
                        if self.state.pending_mint_quotes.contains_key(&extra_qid)
                            || self.state.recent_issued_mint_quotes.contains_key(&extra_qid)
                            || opts.skip_mint_quote_ids.contains(&extra_qid)
                        {
                            continue;
                        }
                        if let Ok(extra_q) = self
                            .fetch_verified_mint_quote_quorum(&fed_rec, &extra_qid)
                            .await
                        {
                            if extra_q.state == MintQuoteState::Issued {
                                continue;
                            }
                            let is_paid = extra_q.state == MintQuoteState::Paid;
                            self.state.pending_mint_quotes.insert(
                                extra_qid.clone(),
                                PendingMintQuoteRecord {
                                    fed_id: iref.fed_id,
                                    quote: extra_q,
                                    allocated_counter: None,
                                    claim_key_index: iref.claim_key_index,
                                    created_at: now_secs,
                                },
                            );
                            if is_paid {
                                match self
                                    .claim_mint_quote_with_index(
                                        &iref.fed_id,
                                        &extra_qid,
                                        iref.claim_key_index,
                                    )
                                    .await
                                {
                                    Ok((note, _)) => {
                                        summary.recovered_mints.push(extra_qid.clone());
                                        summary.recovered_mint_amounts.push((extra_qid, note.amount));
                                    }
                                    Err(e) => {
                                        summary.errors.push(format!("top-up mint claim {extra_qid}: {e}"));
                                        summary.blocked_mint_failures.push((
                                            extra_qid,
                                            hex::encode(iref.fed_id),
                                            e,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
                Err(ScrupleError::Api { status: 404, .. }) => {
                    self.state.recent_issued_mint_quotes.remove(&iref.quote_id);
                }
                Err(_) => {}
            }
        }

        // 3. Replay pending receives (single and batched, using `token_str` or `raw_notes` fallback),
        //    reconciling already-spent inputs via `/v1/restore` first (zero preimage reveal) and
        //    dispatching still-unspent receives by their persisted `PendingReceiveMode` (`P1-26`).
        let rx_items: Vec<(String, String, PendingReceiveMode, u32, u32, u64)> = self
            .state
            .pending_receives
            .iter()
            .filter_map(|(k, r)| {
                let tok = if !r.token_str.is_empty() {
                    Some(r.token_str.clone())
                } else if !r.raw_notes.is_empty()
                    && let Some(fed_hex) = k.split(':').next()
                    && let Ok(fed_bytes) = hex::decode(fed_hex)
                    && let Ok(fed_id) = <[u8; 32]>::try_from(fed_bytes)
                    && let Some(fed_rec) = self.state.federations.get(fed_hex)
                {
                    let gw = fed_rec.guardian_urls.first().cloned().unwrap_or_default();
                    (TokenV1 {
                        version: TOKEN_VERSION_V1,
                        suite_id: fed_rec.info.suite_id,
                        fed_id,
                        gateway_url: gw,
                        memo: String::new(),
                        notes: r
                            .raw_notes
                            .iter()
                            .map(PersistedCompactNote::to_compact_note)
                            .collect(),
                    })
                    .encode_string()
                    .ok()
                } else {
                    None
                }?;
                Some((
                    k.clone(),
                    tok,
                    r.mode.clone(),
                    r.out_tree_id,
                    r.hd_counter,
                    r.out_amount,
                ))
            })
            .collect();
        for (key, tok, mode, out_tree_id, hd_counter, out_amount) in rx_items {
            // Check whether input nullifiers are already Spent/Pruned BEFORE dispatching by mode
            // so crashed HTLC claims, HTLC refunds, P2PK refunds, and legacy Plain-mode WAL
            // records all reconcile via `/v1/restore` without failing Gate 5 or revealing preimages.
            let mut confirmed_all_unspent = false;
            if let Ok(parsed_tok) = TokenV1::decode_string(strip_token_uri_prefix(&tok))
                && !parsed_tok.notes.is_empty()
            {
                let fed_id = parsed_tok.fed_id;
                let in_tree_id = parsed_tok.notes[0].tree_id;
                let mut pre_nfs = Vec::with_capacity(parsed_tok.notes.len());
                let mut nf_ok = true;
                for cn in &parsed_tok.notes {
                    let lh = match &cn.lock_desc {
                        Some(raw) => match LockDescriptor::from_bytes(raw) {
                            Ok(d) => d.lock_hash(),
                            Err(_) => {
                                nf_ok = false;
                                break;
                            }
                        },
                        None => BEARER_LOCK_HASH,
                    };
                    match compute_commitment(
                        &fed_id,
                        cn.tree_id,
                        cn.amount,
                        &lh,
                        &compute_note_id(&cn.secret),
                    ) {
                        Ok(cm) => pre_nfs.push(compute_nullifier(&fed_id, cn.tree_id, &cm, &cn.secret)),
                        Err(_) => {
                            nf_ok = false;
                            break;
                        }
                    }
                }
                if nf_ok
                    && let Ok(states) = self
                        .checkstate_quorum_agreed(&fed_id, in_tree_id, &pre_nfs, None)
                        .await
                    && !states.is_empty()
                {
                    if states
                        .iter()
                        .all(|st| matches!(st, Some(NullifierState::Unspent)))
                    {
                        confirmed_all_unspent = true;
                    } else if states
                        .iter()
                        .any(|st| matches!(st, Some(NullifierState::Spent | NullifierState::Pruned)))
                    {
                        let act_kind = match mode {
                            PendingReceiveMode::Refund | PendingReceiveMode::P2pkRefund => {
                                EcashTxKind::Reclaim
                            }
                            PendingReceiveMode::Plain | PendingReceiveMode::HtlcClaim { .. } => {
                                EcashTxKind::Receive
                            }
                        };
                        match self.derive_hd_output(&fed_id, out_tree_id, hd_counter, out_amount) {
                            Ok(derived) => match self
                                .reconcile_hd_output_via_restore(
                                    &fed_id,
                                    out_tree_id,
                                    hd_counter,
                                    out_amount,
                                    &derived.secret,
                                    &derived.commitment,
                                )
                                .await
                            {
                                Ok(HdRestoreOutcome::Recovered(note)) => {
                                    self.finalize_recovered_receive_state(
                                        &key,
                                        None,
                                        &pre_nfs,
                                        act_kind,
                                        &note,
                                        out_amount,
                                    );
                                    if let PendingReceiveMode::HtlcClaim { preimage } = &mode {
                                        self.state
                                            .htlc_secrets
                                            .remove(&hex::encode(compute_htlc_digest(preimage)));
                                        self.state.htlc_secrets.remove(&hex::encode(
                                            compute_htlc_sha256_digest(preimage),
                                        ));
                                    }
                                    summary.recovered_receives.push(note.id);
                                    continue;
                                }
                                Ok(HdRestoreOutcome::AlreadySpent) => {
                                    self.finalize_already_spent_receive_state(
                                        &key,
                                        None,
                                        &pre_nfs,
                                        act_kind,
                                    );
                                    if let PendingReceiveMode::HtlcClaim { preimage } = &mode {
                                        self.state
                                            .htlc_secrets
                                            .remove(&hex::encode(compute_htlc_digest(preimage)));
                                        self.state.htlc_secrets.remove(&hex::encode(
                                            compute_htlc_sha256_digest(preimage),
                                        ));
                                    }
                                    continue;
                                }
                                Ok(HdRestoreOutcome::NotFound) => {
                                    if states.iter().all(|st| {
                                        matches!(
                                            st,
                                            Some(NullifierState::Spent | NullifierState::Pruned)
                                        )
                                    }) {
                                        self.state.pending_receives.remove(&key);
                                        continue;
                                    }
                                }
                                Err(re) => {
                                    summary.errors.push(format!("receive {key} restore: {re}"));
                                    continue;
                                }
                            },
                            Err(de) => {
                                summary.errors.push(format!("receive {key} derive: {de}"));
                                continue;
                            }
                        }
                    }
                }
            }

            match mode {
                PendingReceiveMode::Plain => match self.receive_token_with_outcome(&tok, true).await {
                    Ok((outcome, _)) => summary.recovered_receives.push(outcome.note.id),
                    Err(e) => summary.errors.push(format!("receive {key}: {e}")),
                },
                PendingReceiveMode::HtlcClaim { preimage } => {
                    match self.htlc_claim(&tok, preimage).await {
                        Ok((note, _)) => summary.recovered_receives.push(note.id),
                        Err(e) => {
                            // If the HTLC input is confirmed still Unspent and its attested
                            // locktime already expired, our claim never committed and cannot
                            // safely reveal the preimage — clear the stale WAL entry so it
                            // does not wedge `remove_federation`.
                            if confirmed_all_unspent && e.to_string().contains("already expired") {
                                self.state.pending_receives.remove(&key);
                            }
                            summary.errors.push(format!("receive htlc_claim {key}: {e}"));
                        }
                    }
                }
                PendingReceiveMode::Refund => match self.htlc_refund(&tok).await {
                    Ok((note, _)) => summary.recovered_receives.push(note.id),
                    Err(e) => summary.errors.push(format!("receive htlc_refund {key}: {e}")),
                },
                PendingReceiveMode::P2pkRefund => match self.reclaim_expired_p2pk(&tok).await {
                    Ok((note, _)) => summary.recovered_receives.push(note.id),
                    Err(e) => summary.errors.push(format!("receive p2pk_refund {key}: {e}")),
                },
            }
        }

        // 4. Submit / poll pending melts, reconciling committed-quote drops and partial
        //    nullifier conflicts via `GET /v1/melt/quote/xsl/{qid}` + per-note quorum `checkstate`
        //    so unspent notes are never trapped in `PendingMelt` and committed melts are never dropped.
        let melt_items: Vec<(Hash32, String, bool)> = self
            .state
            .pending_melts
            .values()
            .map(|m| (m.fed_id, m.quote_id.clone(), m.submitted))
            .collect();
        for (fed_id, qid, submitted) in melt_items {
            if !submitted
                && let Some(rec) = self.state.pending_melts.get(&qid).cloned()
            {
                // Pre-check quote state before re-proving/re-submitting so a melt already
                // committed before a crash advances straight to `poll_melt`, and an
                // expired/conflicted unsubmitted melt reconciles each note individually.
                if let Ok(true) = self
                    .try_reconcile_conflicted_unsubmitted_melt(&fed_id, &rec, false)
                    .await
                {
                    summary.recovered_melts.push(qid);
                    continue;
                }
                if self
                    .state
                    .pending_melts
                    .get(&qid)
                    .is_some_and(|m| m.submitted)
                {
                    summary.recovered_melts.push(qid.clone());
                } else if let Err(e) = self.execute_pending_melt(&qid).await {
                    if matches!(
                        &e,
                        ScrupleError::Api { status: 400 | 409, .. }
                            | ScrupleError::Api { code: 4002, .. }
                    ) && let Some(rec_after) = self.state.pending_melts.get(&qid).cloned()
                    {
                        if let Ok(true) = self
                            .try_reconcile_conflicted_unsubmitted_melt(&fed_id, &rec_after, true)
                            .await
                        {
                            summary.recovered_melts.push(qid);
                            continue;
                        }
                        if self
                            .state
                            .pending_melts
                            .get(&qid)
                            .is_some_and(|m| m.submitted)
                        {
                            summary.recovered_melts.push(qid.clone());
                        } else {
                            summary.errors.push(format!("melt submit {qid}: {e}"));
                            continue;
                        }
                    } else {
                        summary.errors.push(format!("melt submit {qid}: {e}"));
                        continue;
                    }
                }
            }
            match self.poll_melt(&fed_id, &qid).await {
                Ok(q)
                    if matches!(
                        q.state,
                        MeltState::Confirmed | MeltState::Refunded | MeltState::Expired
                    ) =>
                {
                    if !summary.recovered_melts.contains(&qid) {
                        summary.recovered_melts.push(qid);
                    }
                }
                Ok(_) => {}
                Err(e) => summary.errors.push(format!("melt poll {qid}: {e}")),
            }
        }
        let _ = self.save().await;
        Ok(summary)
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
    pub(crate) async fn consolidate_notes_until(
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

    pub(crate) async fn consolidate_one_chunk(&mut self, fed_id: &Hash32) -> ScrupleResult<bool> {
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
            send_counter: None,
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
            tx_kind: EcashTxKind::Consolidation,
        };
        self.set_notes_state(
            &ids,
            EcashNoteState::PendingSend {
                request_id: req_id.clone(),
            },
        );
        self.state.pending_sends.insert(req_id.clone(), pending);
        self.save().await?;

        self.resume_pending_send_inner(&req_id, None, Some(EcashTxKind::Consolidation))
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
            // M12 dust-piggyback packing (`P1-5`): pack 1 largest + up to 3 smallest retired notes
            // per batch so sub-`swap_fee` dust notes piggyback above `swap_fee_grains` cleanly!
            let batches = pack_m12_migration_batches(notes);
            for chunk in batches {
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
                for n in &chunk {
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
                    send_counter: None,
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
                    tx_kind: EcashTxKind::TreeMigration,
                };
                self.set_notes_state(
                    &ids,
                    EcashNoteState::PendingSend {
                        request_id: req_id.clone(),
                    },
                );
                self.state.pending_sends.insert(req_id.clone(), pending);
                self.save().await?;

                self.resume_pending_send_inner(&req_id, None, Some(EcashTxKind::TreeMigration))
                    .await?;
                migrated += chunk.len();
            }
        }
        Ok(migrated)
    }
}

#[cfg(test)]
mod crash_recovery_tests {
    use super::*;
    use crate::ecash::engine::tests::{
        build_valid_bucket0_subtree_and_root, make_test_3of4_with_keys, DummyProver, FixedClock,
        MemStorage,
    };
    use crate::traits::{HttpResponse, TransportError};
    use async_trait::async_trait;
    use scruple_cash_core::{
        compute_htlc_digest, format_address_bech32m, CheckStateRequest, CheckStateResponse,
        HtlcLock, MeltQuote, MeltQuoteRequest, MeltResponse, MeltSpeed, MeltState,
        MerkleSubtreeResponse, Network, RestoreHintEntry, RestoreRequest, RestoreResponse,
        ADDR_VERSION_SQISIGN_L1,
    };
    use std::sync::{Arc, Mutex};

    const GOLDEN_24W: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";

    struct CrashSwapMockTransport {
        info: FederationInfo,
        sks: Vec<fips204::ml_dsa_65::PrivateKey>,
        leaves: Mutex<Vec<(u32, Hash32)>>,
        root: Mutex<MerkleRootResponse>,
        subtree: Mutex<MerkleSubtreeResponse>,
        spent_nfs: Mutex<BTreeSet<Hash32>>,
        hints: Mutex<Vec<RestoreHintEntry>>,
        idempotency_cache: Mutex<BTreeMap<String, SwapResponse>>,
        committed_req_ids: Mutex<BTreeSet<String>>,
        /// When true, `/v1/swap` commits on the mint (marks inputs spent, appends outputs &
        /// hints, caches idempotency response if `cache_idempotency` is true) and then returns
        /// HTTP 503 across all failover guardians simulating a dropped connection / crash right after commit!
        fail_after_commit: Mutex<bool>,
        cache_idempotency: Mutex<bool>,
        /// Optional forced HTTP 409 on `/v1/swap` (simulating partial conflict without committing).
        force_swap_409: Mutex<bool>,
        melt_quote_posts: Mutex<usize>,
        melt_quotes: Mutex<BTreeMap<String, MeltQuote>>,
    }

    impl CrashSwapMockTransport {
        fn new(info: FederationInfo, sks: Vec<fips204::ml_dsa_65::PrivateKey>, epoch_ts: u64) -> Self {
            let tree = info.trees.active_tree_id;
            let (root, subtree) =
                build_valid_bucket0_subtree_and_root(&info, &sks, tree, 1, epoch_ts, &[]);
            Self {
                info,
                sks,
                leaves: Mutex::new(Vec::new()),
                root: Mutex::new(root),
                subtree: Mutex::new(subtree),
                spent_nfs: Mutex::new(BTreeSet::new()),
                hints: Mutex::new(Vec::new()),
                idempotency_cache: Mutex::new(BTreeMap::new()),
                committed_req_ids: Mutex::new(BTreeSet::new()),
                fail_after_commit: Mutex::new(false),
                cache_idempotency: Mutex::new(true),
                force_swap_409: Mutex::new(false),
                melt_quote_posts: Mutex::new(0),
                melt_quotes: Mutex::new(BTreeMap::new()),
            }
        }

        fn append_leaf(&self, cm: Hash32, epoch_ts: u64) -> u32 {
            let tree = self.info.trees.active_tree_id;
            let mut leaves = self.leaves.lock().unwrap();
            let idx = leaves.len() as u32;
            leaves.push((idx, cm));
            let next_epoch = self.root.lock().unwrap().epoch_id + 1;
            let (root, sub) = build_valid_bucket0_subtree_and_root(
                &self.info,
                &self.sks,
                tree,
                next_epoch,
                epoch_ts,
                &leaves,
            );
            *self.root.lock().unwrap() = root;
            *self.subtree.lock().unwrap() = sub;
            idx
        }

        fn set_epoch_ts(&self, epoch_ts: u64) {
            let tree = self.info.trees.active_tree_id;
            let leaves = self.leaves.lock().unwrap().clone();
            let next_epoch = self.root.lock().unwrap().epoch_id + 1;
            let (root, sub) = build_valid_bucket0_subtree_and_root(
                &self.info,
                &self.sks,
                tree,
                next_epoch,
                epoch_ts,
                &leaves,
            );
            *self.root.lock().unwrap() = root;
            *self.subtree.lock().unwrap() = sub;
        }
    }

    #[async_trait(?Send)]
    impl ScrupleTransport for CrashSwapMockTransport {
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
            if let Some(pos) = url.find("/v1/melt/quote/xsl/") {
                let qid = &url[pos + "/v1/melt/quote/xsl/".len()..];
                if let Some(q) = self.melt_quotes.lock().unwrap().get(qid).cloned() {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&q).unwrap(),
                    });
                }
            }
            Ok(HttpResponse {
                status: 404,
                body: Vec::new(),
            })
        }

        async fn post_json(&self, url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
            if url.ends_with("/v1/checkstate") {
                let req: CheckStateRequest = serde_json::from_str(body_json).unwrap();
                let spent = self.spent_nfs.lock().unwrap();
                let states = req
                    .nullifiers
                    .iter()
                    .map(|nf| {
                        if spent.contains(nf) {
                            NullifierState::Spent
                        } else {
                            NullifierState::Unspent
                        }
                    })
                    .collect();
                let resp = CheckStateResponse {
                    tree_id: req.tree_id,
                    states,
                    preimages: Vec::new(),
                };
                return Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&resp).unwrap(),
                });
            }
            if url.ends_with("/v1/restore") {
                let req: RestoreRequest = serde_json::from_str(body_json).unwrap();
                let wanted: BTreeSet<[u8; 16]> = req.hint_tags.into_iter().collect();
                let hints: Vec<RestoreHintEntry> = self
                    .hints
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|h| wanted.contains(&h.tag))
                    .cloned()
                    .collect();
                return Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&RestoreResponse { hints }).unwrap(),
                });
            }
            if url.ends_with("/v1/swap") {
                let req: SwapRequest = serde_json::from_str(body_json).unwrap();
                if *self.force_swap_409.lock().unwrap() {
                    return Ok(HttpResponse {
                        status: 409,
                        body: br#"{"code":4002,"detail":"nullifier already spent"}"#.to_vec(),
                    });
                }
                if *self.fail_after_commit.lock().unwrap()
                    && self
                        .committed_req_ids
                        .lock()
                        .unwrap()
                        .contains(&req.request_id)
                {
                    return Ok(HttpResponse {
                        status: 503,
                        body: br#"{"code":5000,"detail":"dropped after commit"}"#.to_vec(),
                    });
                }
                if let Some(cached) = self.idempotency_cache.lock().unwrap().get(&req.request_id).cloned() {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&cached).unwrap(),
                    });
                }
                {
                    let spent = self.spent_nfs.lock().unwrap();
                    if req.nullifiers.iter().any(|nf| spent.contains(nf)) {
                        return Ok(HttpResponse {
                            status: 409,
                            body: br#"{"code":4002,"detail":"nullifier already spent"}"#.to_vec(),
                        });
                    }
                }
                {
                    let mut spent = self.spent_nfs.lock().unwrap();
                    for nf in &req.nullifiers {
                        spent.insert(*nf);
                    }
                }
                self.committed_req_ids
                    .lock()
                    .unwrap()
                    .insert(req.request_id.clone());
                let epoch_ts = self.root.lock().unwrap().epoch_timestamp;
                let mut leaf_indices = Vec::new();
                for (i, cm) in req.out_commitments.iter().enumerate() {
                    let idx = self.append_leaf(*cm, epoch_ts);
                    leaf_indices.push(idx);
                    if let Some(h) = req.recovery_hints.get(i) {
                        self.hints.lock().unwrap().push(RestoreHintEntry {
                            tag: h.tag,
                            tree_id: req.out_tree_id,
                            leaf_index: idx,
                            ciphertext: h.ciphertext.clone(),
                        });
                    }
                }
                let cur_root = self.root.lock().unwrap().clone();
                let resp = SwapResponse {
                    request_id: req.request_id.clone(),
                    out_tree_id: req.out_tree_id,
                    leaf_indices,
                    new_root: cur_root.anchor_root,
                    epoch_id: cur_root.epoch_id,
                    epoch_timestamp: cur_root.epoch_timestamp,
                    guardian_sigs: cur_root.guardian_sigs.clone(),
                };
                if *self.cache_idempotency.lock().unwrap() {
                    self.idempotency_cache
                        .lock()
                        .unwrap()
                        .insert(req.request_id, resp.clone());
                }
                if *self.fail_after_commit.lock().unwrap() {
                    return Ok(HttpResponse {
                        status: 503,
                        body: br#"{"code":5000,"detail":"dropped after commit"}"#.to_vec(),
                    });
                }
                return Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&resp).unwrap(),
                });
            }
            if url.ends_with("/v1/melt/quote/xsl") {
                let req: MeltQuoteRequest = serde_json::from_str(body_json).unwrap();
                let mut posts = self.melt_quote_posts.lock().unwrap();
                *posts += 1;
                let qid = format!("mq_reuse_{}", *posts);
                let quote = MeltQuote {
                    quote_id: qid.clone(),
                    address: req.address,
                    amount_grains: req.amount_grains,
                    fee_reserve_grains: self.info.fees.min_melt_fee_reserve_grains,
                    speed: req.speed,
                    state: MeltState::Unpaid,
                    expiry_unix: 2_000,
                    l1_txid: None,
                    change_leaf_indices: Vec::new(),
                    refund_leaf_index: None,
                    confirmations: 0,
                    required_confirmations: 3,
                    guardian_sigs: Vec::new(),
                };
                self.melt_quotes.lock().unwrap().insert(qid, quote.clone());
                return Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&quote).unwrap(),
                });
            }
            if url.ends_with("/v1/melt/xsl") {
                let req: scruple_cash_core::MeltRequest = serde_json::from_str(body_json).unwrap();
                if let Some(q) = self.melt_quotes.lock().unwrap().get_mut(&req.quote_id) {
                    q.state = MeltState::Pending;
                }
                let cur_root = self.root.lock().unwrap().clone();
                let resp = MeltResponse {
                    request_id: req.request_id,
                    quote_id: req.quote_id,
                    state: MeltState::Pending,
                    l1_txid: None,
                    confirmations: 0,
                    required_confirmations: 3,
                    change_leaf_indices: Vec::new(),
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

    async fn setup_engine_with_note(
        amount: u64,
        epoch_ts: u64,
    ) -> (
        ScrupleEcashEngine<CrashSwapMockTransport, MemStorage, DummyProver, FixedClock>,
        Arc<CrashSwapMockTransport>,
        Hash32,
        String,
    ) {
        let (info, sks) = make_test_3of4_with_keys(1);
        let fed_id = info.federation_id;
        let base_url = info.custody.guardians[0].url.clone();
        let active_tree = info.trees.active_tree_id;
        let transport = Arc::new(CrashSwapMockTransport::new(info.clone(), sks, epoch_ts));
        let storage = Arc::new(MemStorage(Mutex::new(BTreeMap::new())));
        let mut engine = ScrupleEcashEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "crash_test".into(),
            transport.clone(),
            storage,
            Arc::new(DummyProver),
            Arc::new(FixedClock(epoch_ts)),
        )
        .await
        .unwrap();
        engine
            .join_federation(std::slice::from_ref(&base_url), None)
            .await
            .unwrap();
        let secret = [0x42u8; 32];
        let cm = compute_commitment(
            &fed_id,
            active_tree,
            amount,
            &BEARER_LOCK_HASH,
            &compute_note_id(&secret),
        )
        .unwrap();
        let leaf_idx = transport.append_leaf(cm, epoch_ts);
        let (path, root) = engine
            .fetch_verified_subtree_path(&fed_id, active_tree, leaf_idx, &cm, None)
            .await
            .unwrap();
        engine.insert_unspent_note_if_absent(
            fed_id,
            active_tree,
            leaf_idx,
            amount,
            BEARER_LOCK_HASH,
            secret,
            Some(0),
            path,
            root,
        );
        engine.save().await.unwrap();
        (engine, transport, fed_id, base_url)
    }

    #[tokio::test]
    async fn p0_12_htlc_and_p2pk_send_crash_recovery_warm_and_expired_cache() {
        // Case 1: Warm idempotency cache after crash during `htlc_create_note` persists
        // locked `OutgoingTokenRecord` into `outgoing_tokens` before clearing `pending_sends`.
        let (mut engine, transport, fed_id, _) = setup_engine_with_note(50_000, 1_000).await;
        let rx_pk = engine.user_lock_pk;
        let preimage = [0x5au8; 32];
        let digest = compute_htlc_digest(&preimage);

        *transport.fail_after_commit.lock().unwrap() = true;
        *transport.cache_idempotency.lock().unwrap() = true;
        let err = engine
            .htlc_create_note(&fed_id, 20_000, digest, rx_pk, 600, "atomic-warm")
            .await
            .unwrap_err();
        assert!(err.is_ambiguous(), "expected OutcomeAmbiguous, got: {err}");
        assert_eq!(engine.state.pending_sends.len(), 1);
        assert!(engine.state.outgoing_tokens.is_empty());

        *transport.fail_after_commit.lock().unwrap() = false;
        let summary = engine.recover_pending().await.unwrap();
        assert!(summary.errors.is_empty(), "errors: {:?}", summary.errors);
        assert!(engine.state.pending_sends.is_empty());
        assert_eq!(engine.state.outgoing_tokens.len(), 1);
        let out = &engine.state.outgoing_tokens[0];
        assert!(out.has_lock_descriptor);
        assert_eq!(out.amount_grains, 20_000);
        assert!(matches!(
            crate::ecash::decode_token_offline(&out.token).unwrap().notes[0].lock,
            crate::ecash::DecodedLock::Htlc { .. }
        ));

        // Case 2: Expired idempotency cache (409/4002) after crash during `send_p2pk` with
        // `secret_override` reconstructs the locked P2PK `OutgoingTokenRecord` via `/v1/restore`.
        let (mut engine2, transport2, fed_id2, _) = setup_engine_with_note(50_000, 1_000).await;
        let rx_pk2 = engine2.user_lock_pk;
        *transport2.fail_after_commit.lock().unwrap() = true;
        *transport2.cache_idempotency.lock().unwrap() = false;
        let err2 = engine2
            .send_p2pk(&fed_id2, 15_000, rx_pk2, 1_800, Some([0x77u8; 32]), "tip-p2pk")
            .await
            .unwrap_err();
        assert!(err2.is_ambiguous(), "expected OutcomeAmbiguous, got: {err2}");
        assert_eq!(engine2.state.pending_sends.len(), 1);

        *transport2.fail_after_commit.lock().unwrap() = false;
        let summary2 = engine2.recover_pending().await.unwrap();
        assert!(summary2.errors.is_empty(), "errors: {:?}", summary2.errors);
        assert!(engine2.state.pending_sends.is_empty());
        assert_eq!(engine2.state.outgoing_tokens.len(), 1);
        let out2 = &engine2.state.outgoing_tokens[0];
        assert!(out2.has_lock_descriptor);
        assert_eq!(out2.amount_grains, 15_000);
        assert!(matches!(
            crate::ecash::decode_token_offline(&out2.token).unwrap().notes[0].lock,
            crate::ecash::DecodedLock::P2pk { locktime: 1_800, .. }
        ));
    }

    #[tokio::test]
    async fn p1_26_pending_receive_mode_dispatch_and_pre_gate5_htlc_crash_recovery() {
        let (mut engine, transport, fed_id, base_url) = setup_engine_with_note(50_000, 1_000).await;
        let my_pk = engine.user_lock_pk;
        let active_tree = transport.info.trees.active_tree_id;
        let preimage = [0x88u8; 32];
        let digest = compute_htlc_digest(&preimage);

        // Create an incoming HTLC note on the mint (locktime = 1_500 > epoch_ts = 1_000).
        let lock = LockDescriptor::Htlc(HtlcLock {
            htlc_digest: digest,
            receiver_pk: my_pk,
            locktime: 1_500,
            refund_pk: my_pk,
        });
        let htlc_secret = [0x91u8; 32];
        let htlc_cm = compute_commitment(
            &fed_id,
            active_tree,
            10_000,
            &lock.lock_hash(),
            &compute_note_id(&htlc_secret),
        )
        .unwrap();
        let htlc_leaf = transport.append_leaf(htlc_cm, 1_000);
        let htlc_tok = TokenV1 {
            version: TOKEN_VERSION_V1,
            suite_id: SUITE_PQ_STARK_BLAKE3,
            fed_id,
            gateway_url: base_url.clone(),
            memo: "htlc-rx".into(),
            notes: vec![CompactNote {
                tree_id: active_tree,
                leaf_index: htlc_leaf,
                amount: 10_000,
                secret: htlc_secret,
                lock_desc: Some(lock.to_bytes()),
            }],
        }
        .encode_string()
        .unwrap();

        // Simulate crash AFTER `/v1/swap` committed with expired idempotency cache:
        // input nullifier is now SPENT on mint, and `PendingReceiveRecord` has mode `HtlcClaim`.
        *transport.fail_after_commit.lock().unwrap() = true;
        *transport.cache_idempotency.lock().unwrap() = false;
        let err = engine.htlc_claim(&htlc_tok, preimage).await.unwrap_err();
        assert!(!engine.state.pending_receives.is_empty(), "err: {err}");
        let stored_mode = engine
            .state
            .pending_receives
            .values()
            .next()
            .unwrap()
            .mode
            .clone();
        assert_eq!(stored_mode, PendingReceiveMode::HtlcClaim { preimage });

        // Manual retry of `htlc_claim` MUST recover via pre-Gate-5 `/v1/restore` instead of
        // aborting at Gate 5 ("note is not UNSPENT") or wedging `pending_receives`.
        *transport.fail_after_commit.lock().unwrap() = false;
        let (recovered_note, _) = engine.htlc_claim(&htlc_tok, preimage).await.unwrap();
        assert_eq!(recovered_note.amount, 9_999);
        assert!(engine.state.pending_receives.is_empty());

        // Now test `PendingReceiveMode::Refund` dispatch via `recover_pending()` while input is
        // still Unspent after locktime elapses (1_600 >= 1_500).
        let lock2 = LockDescriptor::Htlc(HtlcLock {
            htlc_digest: compute_htlc_digest(&[0x33u8; 32]),
            receiver_pk: [0x22u8; PK_LEN],
            locktime: 1_500,
            refund_pk: my_pk,
        });
        let refund_secret = [0x92u8; 32];
        let refund_cm = compute_commitment(
            &fed_id,
            active_tree,
            12_000,
            &lock2.lock_hash(),
            &compute_note_id(&refund_secret),
        )
        .unwrap();
        let refund_leaf = transport.append_leaf(refund_cm, 1_600);
        transport.set_epoch_ts(1_600);
        let refund_tok = TokenV1 {
            version: TOKEN_VERSION_V1,
            suite_id: SUITE_PQ_STARK_BLAKE3,
            fed_id,
            gateway_url: base_url,
            memo: "htlc-refund".into(),
            notes: vec![CompactNote {
                tree_id: active_tree,
                leaf_index: refund_leaf,
                amount: 12_000,
                secret: refund_secret,
                lock_desc: Some(lock2.to_bytes()),
            }],
        }
        .encode_string()
        .unwrap();
        let refund_nf = compute_nullifier(&fed_id, active_tree, &refund_cm, &refund_secret);
        let rx_key = compute_pending_rx_key(&hex::encode(fed_id), active_tree, &[refund_nf]);
        let cc = engine.state.counters.allocate_next(&fed_id, active_tree).unwrap();
        engine.state.pending_receives.insert(
            rx_key,
            PendingReceiveRecord {
                out_tree_id: active_tree,
                hd_counter: cc,
                request_id: "rx_refund_test".into(),
                token_str: refund_tok,
                raw_notes: Vec::new(),
                fee_grains: 1,
                out_amount: 11_999,
                out_commitments: Vec::new(),
                bind_digest: None,
                recovery_hints: Vec::new(),
                mode: PendingReceiveMode::Refund,
            },
        );
        let summary = engine.recover_pending().await.unwrap();
        assert!(summary.errors.is_empty(), "errors: {:?}", summary.errors);
        assert_eq!(summary.recovered_receives.len(), 1);
        assert!(engine.state.pending_receives.is_empty());
    }

    #[tokio::test]
    async fn p2_28_mixed_state_pending_send_reconciles_unspent_and_spent_inputs() {
        let (mut engine, transport, fed_id, base_url) = setup_engine_with_note(10_000, 1_000).await;
        let active_tree = transport.info.trees.active_tree_id;

        // Add a second unspent note so we can build a 2-input `PendingSendRecord`.
        let secret2 = [0x43u8; 32];
        let cm2 = compute_commitment(
            &fed_id,
            active_tree,
            10_000,
            &BEARER_LOCK_HASH,
            &compute_note_id(&secret2),
        )
        .unwrap();
        let leaf2 = transport.append_leaf(cm2, 1_000);
        let (path2, root2) = engine
            .fetch_verified_subtree_path(&fed_id, active_tree, leaf2, &cm2, None)
            .await
            .unwrap();
        engine.insert_unspent_note_if_absent(
            fed_id,
            active_tree,
            leaf2,
            10_000,
            BEARER_LOCK_HASH,
            secret2,
            Some(1),
            path2,
            root2,
        );

        let id0 = engine.state.notes[0].id.clone();
        let id1 = engine.state.notes[1].id.clone();
        let nf0 = engine.state.notes[0].nullifier().unwrap();
        let nf1 = engine.state.notes[1].nullifier().unwrap();

        // Mark ONLY input 0 as Spent on the mint (simulating sibling device spending note 0
        // while note 1 remains Unspent) and force `/v1/swap` 409.
        transport.spent_nfs.lock().unwrap().insert(nf0);
        *transport.force_swap_409.lock().unwrap() = true;

        engine.set_notes_state(
            &[id0.clone(), id1.clone()],
            EcashNoteState::PendingSend {
                request_id: "swap_mixed".into(),
            },
        );
        engine.state.pending_sends.insert(
            "swap_mixed".into(),
            PendingSendRecord {
                request_id: "swap_mixed".into(),
                fed_id,
                suite_id: SUITE_PQ_STARK_BLAKE3,
                gateway_url: base_url,
                in_tree_id: active_tree,
                out_tree_id: active_tree,
                input_note_ids: vec![id0.clone(), id1.clone()],
                input_nullifiers: vec![nf0, nf1],
                change_counter: None,
                change_amount: 0,
                send_counter: Some(0),
                recipient_secret: [0x55u8; 32],
                recipient_amount: 19_999,
                recipient_lock_desc: None,
                out_commitments: vec![[0x66u8; 32]],
                bind_digest: [0x77u8; 32],
                recovery_hints: Vec::new(),
                fee_grains: 1,
                memo: "mixed".into(),
                is_migration: false,
                is_consolidation: false,
                tx_kind: EcashTxKind::SendBearer,
            },
        );

        let summary = engine.recover_pending().await.unwrap();
        assert!(summary.errors.is_empty(), "errors: {:?}", summary.errors);
        assert!(engine.state.pending_sends.is_empty());
        assert_eq!(engine.state.notes[0].state, EcashNoteState::Spent);
        assert_eq!(engine.state.notes[1].state, EcashNoteState::Unspent);
    }

    #[tokio::test]
    async fn mint_round4_reuses_active_unpaid_melt_quote_for_same_destination() {
        let (mut engine, transport, fed_id, _) = setup_engine_with_note(100_000, 1_000).await;
        let dest = format_address_bech32m(Network::Mainnet, ADDR_VERSION_SQISIGN_L1, &[0x2au8; 32]);

        // Pre-seed an active unpaid melt quote in the cache for `(fed_id, dest, 50_000, Batched)`
        // as if a prior attempt requested `/v1/melt/quote/xsl` and failed before submitting.
        let seeded = MeltQuote {
            quote_id: "mq_cached_1".into(),
            address: dest.clone(),
            amount_grains: 50_000,
            fee_reserve_grains: transport.info.fees.min_melt_fee_reserve_grains,
            speed: MeltSpeed::Batched,
            state: MeltState::Unpaid,
            expiry_unix: 2_000,
            l1_txid: None,
            change_leaf_indices: Vec::new(),
            refund_leaf_index: None,
            confirmations: 0,
            required_confirmations: 3,
            guardian_sigs: Vec::new(),
        };
        transport
            .melt_quotes
            .lock()
            .unwrap()
            .insert("mq_cached_1".into(), seeded.clone());
        engine.cached_unpaid_melt_quotes.insert(
            (fed_id, ADDR_VERSION_SQISIGN_L1, [0x2au8; 32], 50_000, 0),
            seeded,
        );

        let sub = engine
            .melt_to_l1(&fed_id, &dest, 50_000, MeltSpeed::Batched)
            .await
            .unwrap();
        assert_eq!(sub.quote.quote_id, "mq_cached_1");
        assert_eq!(
            *transport.melt_quote_posts.lock().unwrap(),
            0,
            "must reuse active unpaid melt quote instead of POSTing a duplicate /v1/melt/quote/xsl"
        );
    }
}
