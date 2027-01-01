//! SIP-0002 eCash -> L1 melt quotes, batched/immediate execution, and BFT quorum polling (`P3-2`).

use std::collections::BTreeMap;

use scruple_cash_core::{
    compute_commitment, compute_melt_bind_digest_with_refund, compute_note_id, parse_bech32m_for_network, Hash32, MeltQuote, MeltQuoteRequest, MeltRequest, MeltResponse, MeltSpeed, MeltState, MerkleRootResponse,
    NullifierState, BEARER_LOCK_HASH,
    DUST_FLOOR,
};

use super::engine::*;
use super::state::{
    EcashNoteState, EcashTxKind, EcashTxRecord,
    PendingMeltRecord, PendingOutputNote,
};
use crate::error::{ScrupleError, ScrupleResult};
use crate::traits::{
    ScrupleClock, ScrupleStorage, ScrupleTransport, StarkOutputWitnessDto, StarkProveRequest,
    StarkProverBackend,
};

impl<T, S, P, C> ScrupleEcashEngine<T, S, P, C>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    P: StarkProverBackend,
    C: ScrupleClock,
{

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
        let min_melt = info.limits.min_melt_grains;
        let max_melt = info.limits.max_melt_grains;
        if amount_grains < min_melt {
            return Err(ScrupleError::InvalidArgument(format!(
                "withdrawal amount {amount_grains} grains is below mint minimum ({min_melt} grains)"
            )));
        }
        if max_melt > 0 && amount_grains > max_melt {
            return Err(ScrupleError::InvalidArgument(format!(
                "withdrawal amount {amount_grains} grains exceeds mint maximum ({max_melt} grains)"
            )));
        }

        // Consolidate fragmented notes BEFORE requesting `/v1/melt/quote/xsl` so multi-round
        // STARK consolidation finishes before the melt quote expiry clock starts ticking and
        // consolidation errors fail cleanly instead of being swallowed post-quote.
        let est_fee_reserve = match speed {
            MeltSpeed::Batched => info.fees.min_melt_fee_reserve_grains,
            MeltSpeed::Immediate => info.fees.min_melt_fee_reserve_grains.saturating_mul(2),
        };
        let est_needed = amount_grains
            .checked_add(est_fee_reserve)
            .ok_or_else(|| ScrupleError::InvalidArgument("melt_amount overflow".into()))?;
        let mut active_synced_root = synced_root;
        match self.select_unspent_notes(fed_id, est_needed) {
            Ok(_) => {}
            Err(ScrupleError::InsufficientFunds { available, .. }) if available >= est_needed => {
                let swaps = self.consolidate_notes_until(fed_id, est_needed).await?;
                if swaps > 0 {
                    let (_, refreshed_root) = self.sync_federation(fed_id).await?;
                    active_synced_root = refreshed_root;
                }
                self.select_unspent_notes(fed_id, est_needed)?;
            }
            Err(e) => return Err(e),
        }

        let fed_rec = self.federation_rec(fed_id)?.clone();
        let speed_tag = match speed {
            MeltSpeed::Batched => 0u8,
            MeltSpeed::Immediate => 1u8,
        };
        let melt_cache_key = (*fed_id, addr_ver, addr_hash, amount_grains, speed_tag);
        let now_secs = self.clock.now_secs();
        const MELT_QUOTE_REUSE_MARGIN_SECS: u64 = 30;

        // Mint Round-4 (`e5d110f`): reuse an existing unsubmitted `PendingMeltRecord` for the
        // exact same destination address/amount/speed/refund-mode when still `Unpaid` on the mint
        // so retries never burn the federation's per-address active unpaid melt quote cap.
        let matching_pending_qid = self
            .state
            .pending_melts
            .values()
            .find(|pm| {
                !pm.submitted
                    && pm.state == MeltState::Unpaid
                    && pm.fed_id == *fed_id
                    && pm.amount_grains == amount_grains
                    && pm.speed == speed
                    && pm.pending_refund_note.is_some() == use_refund_note
                    && parse_bech32m_for_network(&pm.target_address, self.state.network)
                        .is_ok_and(|(v, h)| v == addr_ver && h == addr_hash)
            })
            .map(|pm| pm.quote_id.clone());
        if let Some(existing_qid) = matching_pending_qid {
            let check_path = format!("/v1/melt/quote/xsl/{existing_qid}");
            if let Ok(live_q) = self
                .get_json_failover::<MeltQuote>(
                    &fed_rec.guardian_urls,
                    fed_rec.cors_proxy_url.as_deref(),
                    &check_path,
                    false,
                )
                .await
                && live_q.quote_id == existing_qid
                && live_q.state == MeltState::Unpaid
                && (live_q.expiry_unix == 0
                    || live_q.expiry_unix > now_secs.saturating_add(MELT_QUOTE_REUSE_MARGIN_SECS))
            {
                return self
                    .execute_pending_melt_inner(&existing_qid, Some(&active_synced_root))
                    .await;
            }
        }

        // Also check the bounded in-memory unpaid melt quote cache for a prior valid quote to the
        // same destination address/amount/speed (e.g., if a previous attempt failed after quote
        // creation during coin selection / proving before persisting `pending_melts`).
        let mut reused_quote: Option<MeltQuote> = None;
        if let Some(cached) = self.cached_unpaid_melt_quotes.get(&melt_cache_key).cloned() {
            let still_fresh = cached.state == MeltState::Unpaid
                && (cached.expiry_unix == 0
                    || cached.expiry_unix > now_secs.saturating_add(MELT_QUOTE_REUSE_MARGIN_SECS));
            if still_fresh {
                let check_path = format!("/v1/melt/quote/xsl/{}", cached.quote_id);
                if let Ok(live_q) = self
                    .get_json_failover::<MeltQuote>(
                        &fed_rec.guardian_urls,
                        fed_rec.cors_proxy_url.as_deref(),
                        &check_path,
                        false,
                    )
                    .await
                    && live_q.quote_id == cached.quote_id
                    && live_q.state == MeltState::Unpaid
                    && live_q.amount_grains == amount_grains
                    && live_q.speed == speed
                    && (live_q.expiry_unix == 0
                        || live_q.expiry_unix
                            > now_secs.saturating_add(MELT_QUOTE_REUSE_MARGIN_SECS))
                    && parse_bech32m_for_network(&live_q.address, self.state.network)
                        .is_ok_and(|(v, h)| v == addr_ver && h == addr_hash)
                {
                    reused_quote = Some(live_q);
                } else {
                    self.cached_unpaid_melt_quotes.remove(&melt_cache_key);
                }
            } else {
                self.cached_unpaid_melt_quotes.remove(&melt_cache_key);
            }
        }

        let quote: MeltQuote = match reused_quote {
            Some(q) => q,
            None => {
                self.post_json_failover(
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
                .await?
            }
        };

        let (quote_ver, quote_hash) =
            parse_bech32m_for_network(&quote.address, self.state.network)?;
        if quote.amount_grains != amount_grains
            || quote.speed != speed
            || quote_ver != addr_ver
            || quote_hash != addr_hash
        {
            return Err(ScrupleError::InvalidResponse(
                "melt quote parameters do not match request".into(),
            ));
        }
        // In federated mode (N > 1), cross-check the melt quote across `>= M` guardians with
        // bounded BFT propagation backoff (`P1-5`, `SCR-07`).
        if fed_rec.info.custody.guardians_total > 1 && fed_rec.guardian_urls.len() > 1 {
            const MELT_CROSS_CHECK_BACKOFFS_MS: &[u64] = &[50, 150, 300];
            let threshold = usize::from(fed_rec.info.custody.threshold).max(1);
            let check_path = format!("/v1/melt/quote/xsl/{}", quote.quote_id);
            let mut agreed = 0usize;
            for attempt in 0..=MELT_CROSS_CHECK_BACKOFFS_MS.len() {
                if attempt > 0 {
                    self.transport
                        .sleep_ms(MELT_CROSS_CHECK_BACKOFFS_MS[attempt - 1])
                        .await;
                }
                let fanout = self
                    .get_json_fanout::<MeltQuote>(
                        &fed_rec.guardian_urls,
                        fed_rec.cors_proxy_url.as_deref(),
                        &check_path,
                        false,
                    )
                    .await;
                agreed = fanout
                    .into_iter()
                    .filter_map(|(_, r)| r.ok())
                    .filter(|q| {
                        q.quote_id == quote.quote_id
                            && q.amount_grains == amount_grains
                            && q.speed == speed
                            && q.fee_reserve_grains == quote.fee_reserve_grains
                            && parse_bech32m_for_network(&q.address, self.state.network)
                                .is_ok_and(|(v, h)| v == addr_ver && h == addr_hash)
                    })
                    .count();
                if agreed >= threshold {
                    break;
                }
            }
            if agreed < threshold {
                return Err(ScrupleError::InvalidAttestation(format!(
                    "melt quote {} quorum cross-check reached only {agreed}/{threshold} guardians",
                    quote.quote_id
                )));
            }
        }
        // Align fee reserve ceiling with upstream `max(base_reserve, DUST_FLOOR) * 4` (`P1-5`),
        // where `base_reserve` is 1x (Batched) or 2x (Immediate) `min_melt_fee_reserve_grains`.
        let base_reserve = match speed {
            MeltSpeed::Batched => info.fees.min_melt_fee_reserve_grains,
            MeltSpeed::Immediate => info.fees.min_melt_fee_reserve_grains.saturating_mul(2),
        };
        const MAX_MELT_FEE_RESERVE_CEILING: u64 = 5_000_000;
        let max_allowed_reserve = base_reserve
            .max(DUST_FLOOR)
            .saturating_mul(4)
            .min(MAX_MELT_FEE_RESERVE_CEILING);
        if quote.fee_reserve_grains > max_allowed_reserve {
            return Err(ScrupleError::InvalidResponse(format!(
                "melt quote fee_reserve_grains ({}) exceeds safety ceiling ({max_allowed_reserve})",
                quote.fee_reserve_grains
            )));
        }

        // Cache the verified unpaid melt quote in memory so retries to the same destination address
        // reuse it instead of consuming additional per-address unpaid quote quota.
        if self.cached_unpaid_melt_quotes.len() >= 16
            && !self.cached_unpaid_melt_quotes.contains_key(&melt_cache_key)
            && let Some(oldest_key) = self.cached_unpaid_melt_quotes.keys().next().cloned()
        {
            self.cached_unpaid_melt_quotes.remove(&oldest_key);
        }
        self.cached_unpaid_melt_quotes
            .insert(melt_cache_key, quote.clone());

        let melt_amount = quote
            .amount_grains
            .checked_add(quote.fee_reserve_grains)
            .ok_or_else(|| ScrupleError::InvalidArgument("melt_amount overflow".into()))?;
        let selected = match self.select_unspent_notes(fed_id, melt_amount) {
            Ok(sel) => sel,
            Err(ScrupleError::InsufficientFunds { available, .. }) if available >= melt_amount => {
                let swaps = self.consolidate_notes_until(fed_id, melt_amount).await?;
                if swaps > 0 {
                    let (_, refreshed_root) = self.sync_federation(fed_id).await?;
                    active_synced_root = refreshed_root;
                }
                self.select_unspent_notes(fed_id, melt_amount)?
            }
            Err(e) => return Err(e),
        };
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
                speed,
                l1_txid: None,
                created_at: self.clock.now_secs(),
            },
        );
        self.save().await?;

        self.execute_pending_melt_inner(&quote.quote_id, Some(&active_synced_root))
            .await
    }

    pub async fn execute_pending_melt(&mut self, quote_id: &str) -> ScrupleResult<MeltSubmission> {
        self.execute_pending_melt_inner(quote_id, None).await
    }

    pub(crate) async fn execute_pending_melt_inner(
        &mut self,
        quote_id: &str,
        known_root: Option<&MerkleRootResponse>,
    ) -> ScrupleResult<MeltSubmission> {
        let mut rec = self
            .state
            .pending_melts
            .get(quote_id)
            .cloned()
            .ok_or_else(|| ScrupleError::InvalidArgument(format!("unknown pending melt {quote_id}")))?;
        let fed_id = rec.fed_id;
        let melt_amount = rec.amount_grains.saturating_add(rec.fee_reserve_grains);

        // Tree-rotation WAL recovery: if this unsubmitted melt allocated change/refund outputs on
        // a tree that rotated before submission, confirm all inputs are UNSPENT via quorum
        // checkstate and re-allocate outputs onto `active_tree_id` before proving.
        let mut active_known_root = known_root.cloned();
        if !rec.submitted {
            let (info, synced_root) = self.sync_federation(&fed_id).await?;
            if active_known_root.is_none() && synced_root.tree_id == rec.in_tree_id {
                active_known_root = Some(synced_root);
            }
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
                let (addr_ver, addr_hash) =
                    parse_bech32m_for_network(&rec.target_address, self.state.network)?;
                let mut new_commitments = Vec::new();
                let mut new_hints = Vec::new();
                let mut new_change_notes = Vec::new();
                for old_chg in &rec.pending_change_notes {
                    let cc = self.state.counters.allocate_next(&fed_id, new_out_tid)?;
                    let derived = self.derive_hd_output(&fed_id, new_out_tid, cc, old_chg.amount)?;
                    new_commitments.push(derived.commitment);
                    new_hints.push(derived.recovery_hint);
                    new_change_notes.push(PendingOutputNote {
                        fed_id,
                        tree_id: new_out_tid,
                        amount: old_chg.amount,
                        lock_hash: BEARER_LOCK_HASH,
                        secret: *derived.secret,
                        hd_counter: cc,
                    });
                }
                let (new_rf_id, new_rf_lh, new_rf_hint, new_rf_note) =
                    if let Some(old_rf) = &rec.pending_refund_note {
                        let rfc = self.state.counters.allocate_next(&fed_id, new_out_tid)?;
                        let rfd = self.derive_hd_output(&fed_id, new_out_tid, rfc, old_rf.amount)?;
                        (
                            Some(rfd.note_id),
                            Some(BEARER_LOCK_HASH),
                            Some(rfd.recovery_hint),
                            Some(PendingOutputNote {
                                fed_id,
                                tree_id: new_out_tid,
                                amount: old_rf.amount,
                                lock_hash: BEARER_LOCK_HASH,
                                secret: *rfd.secret,
                                hd_counter: rfc,
                            }),
                        )
                    } else {
                        (None, None, None, None)
                    };
                let new_bind = compute_melt_bind_digest_with_refund(
                    &rec.request_id,
                    &rec.quote_id,
                    addr_ver,
                    &addr_hash,
                    rec.amount_grains,
                    &new_rf_id.unwrap_or([0u8; 32]),
                    &new_rf_lh.unwrap_or(BEARER_LOCK_HASH),
                    &new_hints,
                    new_rf_hint.as_ref(),
                );
                rec.out_tree_id = new_out_tid;
                rec.pending_change_notes = new_change_notes;
                rec.pending_refund_note = new_rf_note;
                rec.refund_note_id = new_rf_id;
                rec.refund_lock_hash = new_rf_lh;
                rec.refund_recovery_hint = new_rf_hint;
                rec.out_commitments = new_commitments;
                rec.recovery_hints = new_hints;
                rec.bind_digest = new_bind;
                self.state
                    .pending_melts
                    .insert(quote_id.to_string(), rec.clone());
                self.save().await?;
            }
        }

        let selected = self.load_notes_by_ids(&rec.input_note_ids)?;
        let (input_dtos, nullifiers, in_lock_hashes, anchor_root) = self
            .prepare_input_witness_dtos(&fed_id, rec.in_tree_id, &selected, active_known_root.as_ref())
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
        let resp: MeltResponse = match self
            .post_json_failover(
                &fed_rec.guardian_urls,
                fed_rec.cors_proxy_url.as_deref(),
                "/v1/melt/xsl",
                &melt_req,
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
                            "Melt submission outcome unknown for quote {} ({err}); WAL lock preserved for automatic recovery",
                            rec.quote_id
                        ),
                        recovery_ref: Some(rec.quote_id.clone()),
                    });
                }
                return Err(err);
            }
        };

        // Persist `submitted = true` IMMEDIATELY after `POST /v1/melt/xsl` succeeds and
        // BEFORE any follow-up `GET /v1/melt/quote/xsl/{id}` so transient GET failures
        // never cause duplicate re-proving or re-submission on recovery.
        self.cached_unpaid_melt_quotes
            .retain(|_, q| q.quote_id != quote_id);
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
                speed: rec.speed,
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

    /// Roll back a pending melt's locked inputs to `Unspent` ONLY when quorum `/v1/checkstate`
    /// proves EVERY input nullifier is still `UNSPENT`.
    pub(crate) async fn try_rollback_pending_melt(
        &mut self,
        fed_id: &Hash32,
        rec: &PendingMeltRecord,
    ) -> ScrupleResult<bool> {
        if rec.input_nullifiers.is_empty() {
            return Ok(false);
        }
        let states = self
            .checkstate_quorum_agreed(fed_id, rec.in_tree_id, &rec.input_nullifiers, None)
            .await?;
        if states
            .iter()
            .all(|st| matches!(st, Some(NullifierState::Unspent)))
        {
            self.set_notes_state(&rec.input_note_ids, EcashNoteState::Unspent);
            self.state.pending_melts.remove(&rec.quote_id);
            self.state.push_tx_history_dedup(EcashTxRecord {
                id: format!("melt:{}", rec.quote_id),
                kind: EcashTxKind::MeltWithdraw,
                fed_id_hex: hex::encode(fed_id),
                amount_grains: rec.amount_grains,
                fee_grains: 0,
                timestamp: self.clock.now_secs(),
                memo: format!("Expired / cancelled melt to {} (funds returned)", rec.target_address),
                reference: Some(rec.quote_id.clone()),
                counterparty_pubkey: None,
            });
            self.save().await?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Reconcile an unsubmitted `PendingMeltRecord` via quorum `GET /v1/melt/quote/xsl/{qid}`
    /// followed by per-note quorum `/v1/checkstate` (ported from upstream `scruple-cash-wallet`):
    ///
    /// - If quorum `GET /v1/melt/quote/xsl/{qid}` shows OUR quote actually progressed past
    ///   `Unpaid` / `Expired` (e.g. dropped HTTP response after commit), marks `submitted = true`
    ///   and returns `Ok(false)` so the caller proceeds directly to `poll_melt` (preserving
    ///   pending change/refund note finalization).
    /// - If quorum `GET /v1/melt/quote/xsl/{qid}` confirms OUR quote is still `Unpaid`,
    ///   `Expired`, or `404` AND quorum `/v1/checkstate` definitively resolves EVERY input
    ///   (`Spent` / `Pruned` / `Unspent`) — with at least one spent elsewhere OR the quote
    ///   expired/404 OR `allow_all_unspent_rollback` after a submit conflict — reconciles EACH
    ///   input note individually (marking `Spent`/`Pruned` inputs `Spent` and restoring still-
    ///   `Unspent` inputs to `Unspent`), removes the stale `PendingMeltRecord`, and returns
    ///   `Ok(true)`.
    /// - If any input is still `Pending` or lacks quorum agreement (or quote state is unknown),
    ///   retains `PendingMeltRecord` intact so no note is ever orphaned in `PendingMelt`.
    pub(crate) async fn try_reconcile_conflicted_unsubmitted_melt(
        &mut self,
        fed_id: &Hash32,
        rec: &PendingMeltRecord,
        allow_all_unspent_rollback: bool,
    ) -> ScrupleResult<bool> {
        enum QuoteStatus {
            NeverSubmitted { expired_or_gone: bool },
            AlreadySubmitted(MeltState),
            Unknown,
        }

        let fed_rec = self.federation_rec(fed_id)?.clone();
        let path = format!("/v1/melt/quote/xsl/{}", rec.quote_id);
        let threshold = usize::from(fed_rec.info.custody.threshold).max(1);

        let status = if fed_rec.info.custody.guardians_total > 1 && fed_rec.guardian_urls.len() > 1 {
            let fanout = self
                .get_json_fanout::<MeltQuote>(
                    &fed_rec.guardian_urls,
                    fed_rec.cors_proxy_url.as_deref(),
                    &path,
                    false,
                )
                .await;
            let mut never_count = 0usize;
            let mut expired_or_gone_count = 0usize;
            let mut submitted_count = 0usize;
            let mut submitted_state = MeltState::Pending;
            let mut resolved = QuoteStatus::Unknown;
            for (_u, res) in fanout {
                match res {
                    Ok(q) if q.quote_id == rec.quote_id => match q.state {
                        MeltState::Unpaid => {
                            never_count += 1;
                        }
                        MeltState::Expired => {
                            never_count += 1;
                            expired_or_gone_count += 1;
                        }
                        other => {
                            submitted_count += 1;
                            submitted_state = other;
                        }
                    },
                    Err(ScrupleError::Api { status: 404, .. }) => {
                        never_count += 1;
                        expired_or_gone_count += 1;
                    }
                    _ => {}
                }
                if never_count >= threshold {
                    resolved = QuoteStatus::NeverSubmitted {
                        expired_or_gone: expired_or_gone_count >= threshold,
                    };
                    break;
                }
                if submitted_count >= threshold {
                    resolved = QuoteStatus::AlreadySubmitted(submitted_state);
                    break;
                }
            }
            resolved
        } else {
            match self
                .get_json_failover::<MeltQuote>(
                    &fed_rec.guardian_urls,
                    fed_rec.cors_proxy_url.as_deref(),
                    &path,
                    false,
                )
                .await
            {
                Ok(q) if q.quote_id == rec.quote_id => match q.state {
                    MeltState::Unpaid => QuoteStatus::NeverSubmitted {
                        expired_or_gone: false,
                    },
                    MeltState::Expired => QuoteStatus::NeverSubmitted {
                        expired_or_gone: true,
                    },
                    other => QuoteStatus::AlreadySubmitted(other),
                },
                Err(ScrupleError::Api { status: 404, .. }) => QuoteStatus::NeverSubmitted {
                    expired_or_gone: true,
                },
                _ => QuoteStatus::Unknown,
            }
        };

        let quote_expired_or_gone = match status {
            QuoteStatus::AlreadySubmitted(st) => {
                if let Some(m) = self.state.pending_melts.get_mut(&rec.quote_id) {
                    m.submitted = true;
                    m.state = st;
                }
                self.save().await?;
                return Ok(false);
            }
            QuoteStatus::Unknown => return Ok(false),
            QuoteStatus::NeverSubmitted { expired_or_gone } => expired_or_gone,
        };

        let mut note_nf_pairs: Vec<(String, Hash32)> = Vec::with_capacity(rec.input_note_ids.len());
        if rec.input_nullifiers.len() == rec.input_note_ids.len()
            && !rec.input_nullifiers.is_empty()
        {
            for (id, &nf) in rec.input_note_ids.iter().zip(&rec.input_nullifiers) {
                note_nf_pairs.push((id.clone(), nf));
            }
        } else {
            for id in &rec.input_note_ids {
                if let Some(note) = self.state.notes.iter().find(|n| n.id == *id) {
                    note_nf_pairs.push((id.clone(), note.nullifier()?));
                }
            }
        }
        if note_nf_pairs.is_empty() {
            return Ok(false);
        }

        let nfs: Vec<Hash32> = note_nf_pairs.iter().map(|(_, nf)| *nf).collect();
        let states = match self
            .checkstate_quorum_agreed(fed_id, rec.in_tree_id, &nfs, None)
            .await
        {
            Ok(s) => s,
            Err(_) => return Ok(false),
        };
        if states.len() != note_nf_pairs.len() {
            return Ok(false);
        }

        let any_spent_elsewhere = states
            .iter()
            .any(|s| matches!(s, Some(NullifierState::Spent | NullifierState::Pruned)));
        let all_resolved = states.iter().all(|s| {
            matches!(
                s,
                Some(NullifierState::Spent | NullifierState::Pruned | NullifierState::Unspent)
            )
        });
        if !all_resolved {
            return Ok(false);
        }
        if !any_spent_elsewhere && !quote_expired_or_gone && !allow_all_unspent_rollback {
            return Ok(false);
        }

        for ((note_id, _), st) in note_nf_pairs.iter().zip(states.iter()) {
            if let Some(note) = self.state.notes.iter_mut().find(|n| n.id == *note_id) {
                match st {
                    Some(NullifierState::Spent | NullifierState::Pruned) => {
                        note.state = EcashNoteState::Spent;
                    }
                    Some(NullifierState::Unspent) => {
                        note.state = EcashNoteState::Unspent;
                    }
                    _ => unreachable!("all_resolved verified every input"),
                }
            }
        }
        self.state.pending_melts.remove(&rec.quote_id);
        self.save().await?;
        Ok(true)
    }

    /// Poll a submitted melt quote across guardian quorum and finalize change/refund notes on
    /// terminal state with strict Path-A/B invariants and 1,024-leaf subtree verification.
    pub async fn poll_melt(&mut self, fed_id: &Hash32, quote_id: &str) -> ScrupleResult<MeltQuote> {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
        enum TerminalKey {
            Confirmed {
                l1_txid: Option<Hash32>,
                change_leaf_indices: Vec<u32>,
                refund_leaf_index: Option<u32>,
            },
            Refunded {
                change_leaf_indices: Vec<u32>,
                refund_leaf_index: Option<u32>,
            },
            Expired,
        }

        enum MeltPollOutcome {
            TerminalVerified(MeltQuote),
            NonTerminal(MeltQuote),
            QuorumNotFound,
        }

        let fed_rec = self.federation_rec(fed_id)?.clone();
        let path = format!("/v1/melt/quote/xsl/{quote_id}");
        let pending_rec = self.state.pending_melts.get(quote_id).cloned();

        let outcome = if fed_rec.info.custody.guardians_total > 1
            && fed_rec.guardian_urls.len() > 1
        {
            let results = self
                .get_json_fanout::<MeltQuote>(
                    &fed_rec.guardian_urls,
                    fed_rec.cors_proxy_url.as_deref(),
                    &path,
                    false,
                )
                .await;
            let threshold = fed_rec.info.custody.threshold as usize;
            let mut terminal_counts: BTreeMap<TerminalKey, (usize, MeltQuote)> = BTreeMap::new();
            let mut non_terminal_quotes: Vec<MeltQuote> = Vec::new();
            let mut valid_responses = 0usize;
            let mut not_found_count = 0usize;
            let mut last_err: Option<ScrupleError> = None;

            for (_u, r) in results {
                match r {
                    Ok(q) if q.quote_id == quote_id => {
                        valid_responses += 1;
                        let key_opt = match q.state {
                            MeltState::Confirmed => Some(TerminalKey::Confirmed {
                                l1_txid: q.l1_txid,
                                change_leaf_indices: q.change_leaf_indices.clone(),
                                refund_leaf_index: q.refund_leaf_index,
                            }),
                            MeltState::Refunded => Some(TerminalKey::Refunded {
                                change_leaf_indices: q.change_leaf_indices.clone(),
                                refund_leaf_index: q.refund_leaf_index,
                            }),
                            MeltState::Expired => Some(TerminalKey::Expired),
                            _ => None,
                        };
                        if let Some(tk) = key_opt {
                            let entry = terminal_counts.entry(tk).or_insert((0, q));
                            entry.0 += 1;
                        } else {
                            non_terminal_quotes.push(q);
                        }
                    }
                    Ok(_) => {
                        last_err = Some(ScrupleError::InvalidResponse(
                            "melt poll returned mismatched quote_id".into(),
                        ));
                    }
                    Err(ScrupleError::Api { status: 404, .. }) => {
                        not_found_count += 1;
                    }
                    Err(e) => last_err = Some(e),
                }
            }

            if let Some((_, (_, q))) = terminal_counts
                .into_iter()
                .find(|(_, (count, _))| *count >= threshold)
            {
                MeltPollOutcome::TerminalVerified(q)
            } else if not_found_count >= threshold {
                MeltPollOutcome::QuorumNotFound
            } else if valid_responses + not_found_count < threshold {
                return Err(last_err.unwrap_or_else(|| {
                    ScrupleError::Transport(format!(
                        "insufficient guardians responded to poll_melt for {quote_id} (< threshold {threshold})"
                    ))
                }));
            } else if let Some(q) = non_terminal_quotes.into_iter().next() {
                MeltPollOutcome::NonTerminal(q)
            } else {
                return Err(ScrupleError::InvalidResponse(format!(
                    "guardians disagree on terminal melt state for {quote_id} (< threshold {threshold} agreement)"
                )));
            }
        } else {
            match self
                .get_json_failover::<MeltQuote>(
                    &fed_rec.guardian_urls,
                    fed_rec.cors_proxy_url.as_deref(),
                    &path,
                    false,
                )
                .await
            {
                Ok(q) if q.quote_id != quote_id => {
                    return Err(ScrupleError::InvalidResponse(
                        "melt poll returned mismatched quote_id".into(),
                    ));
                }
                Ok(q)
                    if matches!(
                        q.state,
                        MeltState::Confirmed | MeltState::Refunded | MeltState::Expired
                    ) =>
                {
                    MeltPollOutcome::TerminalVerified(q)
                }
                Ok(q) => MeltPollOutcome::NonTerminal(q),
                Err(ScrupleError::Api { status: 404, .. }) => MeltPollOutcome::QuorumNotFound,
                Err(e) => return Err(e),
            }
        };

        let quote = match outcome {
            MeltPollOutcome::QuorumNotFound => {
                if let Some(ref rec) = pending_rec {
                    let _ = self.try_rollback_pending_melt(fed_id, rec).await?;
                }
                return Err(ScrupleError::Api {
                    status: 404,
                    code: 404,
                    detail: format!("melt quote {quote_id} not found across guardian quorum"),
                });
            }
            MeltPollOutcome::NonTerminal(q) => {
                if let Some(m) = self.state.pending_melts.get_mut(quote_id) {
                    m.state = q.state;
                    if q.l1_txid.is_some() {
                        m.l1_txid = q.l1_txid;
                    }
                    self.save().await?;
                }
                return Ok(q);
            }
            MeltPollOutcome::TerminalVerified(q) => q,
        };

        let Some(rec) = pending_rec else {
            return Ok(quote);
        };

        match quote.state {
            MeltState::Confirmed => {
                if quote.l1_txid.is_none() {
                    return Err(ScrupleError::InvalidResponse(
                        "confirmed melt quote missing l1_txid".into(),
                    ));
                }
                if quote.refund_leaf_index.is_some() {
                    return Err(ScrupleError::InvalidResponse(
                        "confirmed melt quote unexpectedly contains refund_leaf_index".into(),
                    ));
                }
                if rec.pending_change_notes.len() != quote.change_leaf_indices.len() {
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
                // Reconcile Activity history with confirmed L1 txid so batched melts show explorer links.
                self.state.push_tx_history_dedup(EcashTxRecord {
                    id: format!("melt:{}", rec.quote_id),
                    kind: EcashTxKind::MeltWithdraw,
                    fed_id_hex: hex::encode(fed_id),
                    amount_grains: rec.amount_grains,
                    fee_grains: rec.fee_reserve_grains,
                    timestamp: self.clock.now_secs(),
                    memo: format!("Withdraw to {}", rec.target_address),
                    reference: quote.l1_txid.map(hex::encode).or(Some(rec.quote_id.clone())),
                    counterparty_pubkey: None,
                });
                self.save().await?;
            }
            MeltState::Refunded => {
                if let Some(rf) = &rec.pending_refund_note {
                    // Strict Path-B invariants: must carry refund_leaf_index and exact change leaves.
                    let leaf_idx = quote.refund_leaf_index.ok_or_else(|| {
                        ScrupleError::InvalidResponse(
                            "Path-B refunded melt quote missing refund_leaf_index".into(),
                        )
                    })?;
                    if rec.pending_change_notes.len() != quote.change_leaf_indices.len() {
                        return Err(ScrupleError::InvalidResponse(format!(
                            "Path-B refunded melt returned {} change leaf indices for {} expected change notes",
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
                    // Strict Path-A invariants: clean un-spend MUST NOT carry refund or change leaves.
                    if quote.refund_leaf_index.is_some() {
                        return Err(ScrupleError::InvalidResponse(
                            "Path-A melt received Refunded with unexpected refund_leaf_index"
                                .into(),
                        ));
                    }
                    if !quote.change_leaf_indices.is_empty() {
                        return Err(ScrupleError::InvalidResponse(format!(
                            "Path-A melt received Refunded with {} unexpected change_leaf_indices",
                            quote.change_leaf_indices.len()
                        )));
                    }
                    self.set_notes_state(&rec.input_note_ids, EcashNoteState::Unspent);
                }
                self.state.pending_melts.remove(quote_id);
                self.state.push_tx_history_dedup(EcashTxRecord {
                    id: format!("melt:{}", rec.quote_id),
                    kind: EcashTxKind::MeltWithdraw,
                    fed_id_hex: hex::encode(fed_id),
                    amount_grains: rec.amount_grains,
                    fee_grains: 0,
                    timestamp: self.clock.now_secs(),
                    memo: format!("Refunded melt to {}", rec.target_address),
                    reference: Some(rec.quote_id.clone()),
                    counterparty_pubkey: None,
                });
                self.save().await?;
            }
            MeltState::Expired => {
                // Only release inputs back to Unspent after quorum checkstate proves all inputs UNSPENT.
                let _ = self.try_rollback_pending_melt(fed_id, &rec).await?;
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
}
