//! SIP-0002 L1 -> eCash mint quotes, quorum verification, SQIsign claim auth, and top-up discovery (`P3-2`).


use std::collections::BTreeSet;

use scruple_cash_core::{
    compute_mint_claim_digest, derive_mint_claim_keypair, parse_bech32m_for_network, sign_message, CustodyMode, Hash32, MintOutputSpec, MintQuote,
    MintQuoteRequest, MintQuoteState, MintRequest, MintResponse, ADDR_VERSION_MULTISIG_SQISIGN_L1, BEARER_LOCK_HASH,
    DUST_FLOOR, PK_LEN,
};
use zeroize::Zeroizing;

use super::attest::{
    verify_mint_quote_sigs,
    verify_mint_response,
};
use super::engine::*;
use super::state::{
    EcashNote, EcashTxKind, EcashTxRecord,
    FederationRecord, IssuedMintQuoteRef, PendingMintQuoteRecord,
};
use crate::error::{ScrupleError, ScrupleResult};
use crate::traits::{
    ScrupleClock, ScrupleStorage, ScrupleTransport,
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

        // Pre-check federation min/max mint limits BEFORE allocating or persisting
        // a monotonic SQIsign claim key counter so out-of-range requests never burn counters.
        let min_mint = rec.info.limits.min_mint_grains;
        let max_mint = rec.info.limits.max_mint_grains;
        if amount_grains < min_mint {
            return Err(ScrupleError::InvalidArgument(format!(
                "deposit amount {amount_grains} grains is below mint minimum ({min_mint} grains)"
            )));
        }
        if max_mint > 0 && amount_grains > max_mint {
            return Err(ScrupleError::InvalidArgument(format!(
                "deposit amount {amount_grains} grains exceeds mint maximum ({max_mint} grains)"
            )));
        }

        let fed_key = hex::encode(fed_id);
        let claim_key_index = {
            let entry = self.state.mint_claim_counters.entry(fed_key).or_insert(0);
            let idx = *entry;
            *entry = idx
                .checked_add(1)
                .ok_or_else(|| ScrupleError::InvalidArgument("mint claim counter overflow".into()))?;
            idx
        };
        // Persist allocated mint claim counter BEFORE issuing the network request so a crash
        // mid-flight can never reuse the same SQIsign claim key on retry (`SCR-07`).
        self.save().await?;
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

        // In federated mode (N > 1), cross-check the freshly created quote across guardians
        // with bounded BFT gossip propagation backoff requiring `>= M` distinct guardians
        // agreeing on `(quote_id, address, amount, expiry_unix, claim_pubkey)` (`P1-1`, `SCR-07`).
        if rec.info.custody.guardians_total > 1 && rec.guardian_urls.len() > 1 {
            const MINT_CROSS_CHECK_BACKOFFS_MS: &[u64] = &[100, 250, 500];
            let threshold = usize::from(rec.info.custody.threshold).max(1);
            let check_path = format!("/v1/mint/quote/xsl/{}", quote.quote_id);
            let mut agreed = 0usize;
            for attempt in 0..=MINT_CROSS_CHECK_BACKOFFS_MS.len() {
                if attempt > 0 {
                    self.transport
                        .sleep_ms(MINT_CROSS_CHECK_BACKOFFS_MS[attempt - 1])
                        .await;
                }
                let fanout = self
                    .get_json_fanout::<MintQuote>(
                        &rec.guardian_urls,
                        rec.cors_proxy_url.as_deref(),
                        &check_path,
                        false,
                    )
                    .await;
                agreed = fanout
                    .into_iter()
                    .filter_map(|(_, r)| r.ok())
                    .filter(|q| {
                        q.quote_id == quote.quote_id
                            && q.address.eq_ignore_ascii_case(&quote.address)
                            && q.amount_grains == amount_grains
                            && q.expiry_unix == quote.expiry_unix
                            && q.claim_pubkey == Some(claim_pubkey)
                            && (q.guardian_sigs == quote.guardian_sigs
                                || verify_mint_quote_sigs(&rec.info, q).is_ok())
                    })
                    .count();
                if agreed >= threshold {
                    break;
                }
            }
            if agreed < threshold {
                return Err(ScrupleError::InvalidAttestation(format!(
                    "mint quote {} cross-check reached only {agreed}/{threshold} guardians",
                    quote.quote_id
                )));
            }
        }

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

    /// Fetch a verified `MintQuote` across all guardians when `N > 1`, selecting the most
    /// progressed ML-DSA-65-verified state (`Issued > Paid > SeenMempool > Unpaid > Expired > DoubleSpendDetected`,
    /// tie-breaking by confirmations, credited grains, and supplemental quote count) (`P1-1`).
    pub(crate) async fn fetch_verified_mint_quote_quorum(
        &self,
        rec: &FederationRecord,
        quote_id: &str,
    ) -> ScrupleResult<MintQuote> {
        let path = format!("/v1/mint/quote/xsl/{quote_id}");
        if rec.info.custody.guardians_total <= 1 || rec.guardian_urls.len() <= 1 {
            let quote: MintQuote = self
                .get_json_failover(&rec.guardian_urls, rec.cors_proxy_url.as_deref(), &path, false)
                .await?;
            if quote.quote_id != quote_id {
                return Err(ScrupleError::InvalidResponse(
                    "mint quote poll returned mismatched quote_id".into(),
                ));
            }
            verify_mint_quote_sigs(&rec.info, &quote)?;
            return Ok(quote);
        }

        let results = self
            .get_json_fanout::<MintQuote>(
                &rec.guardian_urls,
                rec.cors_proxy_url.as_deref(),
                &path,
                false,
            )
            .await;
        let mut last_err: Option<ScrupleError> = None;
        let mut best: Option<MintQuote> = None;
        let mut not_found_count = 0usize;
        let threshold = usize::from(rec.info.custody.threshold).max(1);

        for (_, res) in results {
            match res {
                Ok(q) => {
                    if q.quote_id != quote_id {
                        last_err = Some(ScrupleError::InvalidResponse(
                            "mint quote poll returned mismatched quote_id".into(),
                        ));
                        continue;
                    }
                    if let Err(e) = verify_mint_quote_sigs(&rec.info, &q) {
                        last_err = Some(e);
                        continue;
                    }
                    let replace = match &best {
                        None => true,
                        Some(cur) => mint_quote_progress_key(&q) > mint_quote_progress_key(cur),
                    };
                    if replace {
                        best = Some(q);
                    }
                }
                Err(ScrupleError::Api { status: 404, code, detail }) => {
                    not_found_count += 1;
                    last_err = Some(ScrupleError::Api {
                        status: 404,
                        code,
                        detail,
                    });
                }
                Err(e) => {
                    last_err = Some(e);
                }
            }
        }
        if let Some(q) = best {
            return Ok(q);
        }
        if not_found_count >= threshold {
            return Err(ScrupleError::Api {
                status: 404,
                code: 404,
                detail: format!("mint quote {quote_id} not found across {not_found_count} guardians"),
            });
        }
        Err(last_err.unwrap_or_else(|| {
            ScrupleError::InvalidResponse(format!("failed to poll mint quote {quote_id}"))
        }))
    }

    /// Poll the live status of a deposit mint quote, verifying its ML-DSA-65 signatures across guardians.
    pub async fn poll_mint_quote(
        &mut self,
        fed_id: &Hash32,
        quote_id: &str,
    ) -> ScrupleResult<MintQuote> {
        let rec = self.federation_rec(fed_id)?.clone();
        let quote = self.fetch_verified_mint_quote_quorum(&rec, quote_id).await?;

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
        // parent's SQIsign `claim_key_index` — skipping already-`Issued` quotes without an
        // allocated counter so they never re-insert infinitely (`P1-1`).
        for extra_qid in additional_ids {
            if !self.state.pending_mint_quotes.contains_key(&extra_qid)
                && !self.state.recent_issued_mint_quotes.contains_key(&extra_qid)
                && let Ok(extra_q) = self.fetch_verified_mint_quote_quorum(&rec, &extra_qid).await
                && extra_q.state != MintQuoteState::Issued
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
        self.save().await?;
        Ok(quote)
    }

    /// Claim eCash notes for a `PAID` (or retry-after-drop `ISSUED`) mint quote.
    pub async fn claim_mint_quote(
        &mut self,
        fed_id: &Hash32,
        quote_id: &str,
    ) -> ScrupleResult<(EcashNote, MintResponse)> {
        self.claim_mint_quote_with_index(fed_id, quote_id, None)
            .await
    }

    /// Claim eCash notes for a `PAID` / `ISSUED`-retry mint quote with an optional explicit
    /// SQIsign claim key derivation index override for manual rescue of deep historical quotes (`P1-1`).
    pub async fn claim_mint_quote_with_index(
        &mut self,
        fed_id: &Hash32,
        quote_id: &str,
        explicit_claim_key_index: Option<u32>,
    ) -> ScrupleResult<(EcashNote, MintResponse)> {
        let quote = self.poll_mint_quote(fed_id, quote_id).await?;
        let (allocated, saved_claim_idx) = self
            .state
            .pending_mint_quotes
            .get(quote_id)
            .map(|r| (r.allocated_counter, r.claim_key_index))
            .unwrap_or((None, None));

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
        let (resolved_claim_idx, claim_sk) = self.resolve_mint_claim_secret(
            fed_id,
            quote_id,
            &expected_claim_pk,
            explicit_claim_key_index,
        )?;
        let fed_key_for_counter = hex::encode(fed_id);
        let entry = self
            .state
            .mint_claim_counters
            .entry(fed_key_for_counter)
            .or_insert(0);
        if *entry <= resolved_claim_idx {
            *entry = resolved_claim_idx.saturating_add(1);
        }

        // Never block claiming an already-confirmed Paid (or Issued-retry) L1 deposit with
        // the pocket-change soft cap; funds must land safely in the user's HD wallet first.
        let credited = quote.credited_grains;

        let (info, _root) = self.sync_federation(fed_id).await?;
        let (tree_id, counter) = match allocated {
            // Preserve the exact `(tid, c)` when `quote.state == Issued` so idempotent retry
            // recovers the already-minted leaf even if a tree rotation happened afterward.
            Some((tid, c))
                if quote.state == MintQuoteState::Issued || tid == info.trees.active_tree_id =>
            {
                (tid, c)
            }
            // Uncommitted `Paid` quote whose previously allocated tree rotated before minting:
            // re-allocate a fresh HD counter on the new `active_tree_id` and persist WAL.
            _ => {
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
        let now_secs = self.clock.now_secs();
        // Retain issued quote ref in bounded LRU (64) so subsequent top-ups or auto-split `_ext_`
        // supplemental quotes on this deposit address are automatically discovered (`P1-1`).
        self.state.recent_issued_mint_quotes.insert(
            quote_id.to_string(),
            IssuedMintQuoteRef {
                quote_id: quote_id.to_string(),
                fed_id: *fed_id,
                monitor_until_unix: quote.monitor_until_unix,
                claim_key_index: explicit_claim_key_index
                    .or(saved_claim_idx)
                    .or(Some(resolved_claim_idx)),
                issued_at: now_secs,
            },
        );
        self.state.prune_recent_issued_mint_quotes();
        self.state.push_tx_history_dedup(EcashTxRecord {
            id: format!("mint:{quote_id}"),
            kind: EcashTxKind::MintDeposit,
            fed_id_hex: hex::encode(fed_id),
            amount_grains: note.amount,
            fee_grains: 0,
            timestamp: now_secs,
            memo: format!("Deposit quote {quote_id}"),
            reference: quote.l1_txid.map(hex::encode).or_else(|| Some(quote_id.to_string())),
            counterparty_pubkey: None,
        });
        self.save().await?;
        Ok((note, resp))
    }

    pub(crate) fn resolve_mint_claim_secret(
        &self,
        fed_id: &Hash32,
        quote_id: &str,
        expected_pk: &[u8; PK_LEN],
        explicit_index: Option<u32>,
    ) -> ScrupleResult<(u32, Zeroizing<Vec<u8>>)> {
        const DEFAULT_MINT_CLAIM_SCAN_RADIUS: u32 = 64;
        const MAX_MINT_CLAIM_SCAN_BUDGET: u32 = 256;

        if let Some(idx) = explicit_index {
            let (pk, sk) = derive_mint_claim_keypair(&self.master_seed, fed_id, idx);
            if pk == *expected_pk {
                return Ok((idx, sk));
            }
            return Err(ScrupleError::MintAuthFailed(format!(
                "explicit claim key index {idx} does not match quote {quote_id} claim_pubkey"
            )));
        }

        let mut candidates = Vec::with_capacity(4);
        let mut push_candidate = |idx: u32| {
            if !candidates.contains(&idx) {
                candidates.push(idx);
            }
        };
        if let Some(idx) = self
            .state
            .pending_mint_quotes
            .get(quote_id)
            .and_then(|r| r.claim_key_index)
        {
            push_candidate(idx);
        }
        if let Some(parent_id) = quote_id.split("_ext_").next()
            && parent_id != quote_id
        {
            if let Some(idx) = self
                .state
                .pending_mint_quotes
                .get(parent_id)
                .and_then(|r| r.claim_key_index)
            {
                push_candidate(idx);
            }
            if let Some(idx) = self
                .state
                .recent_issued_mint_quotes
                .get(parent_id)
                .and_then(|r| r.claim_key_index)
            {
                push_candidate(idx);
            }
        }
        if let Some(idx) = self
            .state
            .recent_issued_mint_quotes
            .get(quote_id)
            .and_then(|r| r.claim_key_index)
        {
            push_candidate(idx);
        }
        for &idx in &candidates {
            let (pk, sk) = derive_mint_claim_keypair(&self.master_seed, fed_id, idx);
            if pk == *expected_pk {
                return Ok((idx, sk));
            }
        }

        // Scan outward around `current` (`current`, then `current ± 1..=64`), then continue
        // downward across older persisted history (`(0..current - 64).rev()`), bounded by
        // `MAX_MINT_CLAIM_SCAN_BUDGET` derivations so older / `_ext_` quotes beyond
        // `current - 64` still resolve cleanly (`SCR-07`).
        let current = self
            .state
            .mint_claim_counters
            .get(&hex::encode(fed_id))
            .copied()
            .unwrap_or(0);
        let mut scan_order: Vec<u32> = Vec::with_capacity(MAX_MINT_CLAIM_SCAN_BUDGET as usize);
        let mut seen: BTreeSet<u32> = candidates.into_iter().collect();
        let mut push_scan = |idx: u32| -> bool {
            if (scan_order.len() as u32) >= MAX_MINT_CLAIM_SCAN_BUDGET {
                return false;
            }
            if seen.insert(idx) {
                scan_order.push(idx);
            }
            (scan_order.len() as u32) < MAX_MINT_CLAIM_SCAN_BUDGET
        };
        let _ = push_scan(current);
        for offset in 1..=DEFAULT_MINT_CLAIM_SCAN_RADIUS {
            if let Some(below) = current.checked_sub(offset)
                && !push_scan(below)
            {
                break;
            }
            if let Some(above) = current.checked_add(offset)
                && !push_scan(above)
            {
                break;
            }
        }
        if current > DEFAULT_MINT_CLAIM_SCAN_RADIUS {
            for below in (0..current - DEFAULT_MINT_CLAIM_SCAN_RADIUS).rev() {
                if !push_scan(below) {
                    break;
                }
            }
        }
        for idx in scan_order {
            let (pk, sk) = derive_mint_claim_keypair(&self.master_seed, fed_id, idx);
            if pk == *expected_pk {
                return Ok((idx, sk));
            }
        }
        Err(ScrupleError::MintAuthFailed(format!(
            "wallet does not own SQIsign claim key for mint quote {quote_id}"
        )))
    }
}
