//! SIP-0002 privacy-padded BIP-39 `/v1/restore` multi-guardian union recovery (`P3-2`).

use std::collections::{BTreeMap, BTreeSet};

use scruple_cash_core::{
    compute_commitment, compute_note_id, compute_nullifier, decrypt_recovery_hint, derive_hint_tag,
    derive_note_secret, CompactNote, Hash32, HintTag, MonotonicCounterTracker, NullifierState,
    RestoreHintEntry, RestoreRequest, RestoreResponse, TokenV1, BEARER_LOCK_HASH, MAX_MEMO_LEN,
    MAX_URL_LEN, TOKEN_VERSION_V1,
};

use super::engine::*;
use super::state::{
    EcashNote, EcashTxKind, EcashTxRecord, FederationRecord, OutgoingTokenRecord,
    OutgoingTokenStatus,
};
use super::swap::truncate_utf8_bytes;
use crate::error::{ScrupleError, ScrupleResult};
use crate::traits::{
    ScrupleClock, ScrupleStorage, ScrupleTransport,
    StarkProverBackend,
};

/// Result of probing `/v1/restore` for a single wallet-owned HD output note.
#[derive(Debug, Clone)]
pub(crate) enum HdRestoreOutcome {
    /// Output commitment matched on the federation and is currently `Unspent` (inserted into `state.notes`).
    Recovered(Box<EcashNote>),
    /// Output commitment matched on the federation (proving our swap committed), and the output
    /// note has already been spent (e.g. on a sibling device).
    AlreadySpent,
    /// No matching recovery hint was found on the federation (our swap did not commit).
    NotFound,
}

/// Result of probing `/v1/restore` for a single outgoing bearer or locked (HTLC/P2PK) send output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutgoingRestoreOutcome {
    /// Outgoing output commitment matched and is currently `Unspent` (reconstructed into `state.outgoing_tokens`).
    Recovered,
    /// Outgoing output commitment matched and is already `Spent`/`Pruned` (recipient already claimed it).
    AlreadySpent,
    /// No matching recovery hint was found on the federation.
    NotFound,
}

impl<T, S, P, C> ScrupleEcashEngine<T, S, P, C>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    P: StarkProverBackend,
    C: ScrupleClock,
{
    /// Privacy-padded multiples-of-64 `/v1/restore` query across `>= N - M + 1` guardians
    /// (multi-guardian union so up to `f = N - M` Byzantine guardians cannot censor hints).
    async fn fetch_restore_hints_union(
        &self,
        fed_rec: &FederationRecord,
        real_tags: &[HintTag],
    ) -> ScrupleResult<Vec<RestoreHintEntry>> {
        let padded_tags = build_padded_restore_batch(real_tags);
        let restore_req = RestoreRequest {
            hint_tags: padded_tags,
        };
        if fed_rec.info.custody.guardians_total > 1 && fed_rec.guardian_urls.len() > 1 {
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
            let mut unioned = Vec::new();
            let mut last_err = None;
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
            Ok(unioned)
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
            Ok(resp.hints)
        }
    }

    /// Targeted `/v1/restore` probe for a single allocated HD output `(tree_id, counter, expected_cm)`
    /// used when a `409/4002` conflict occurs after the swap succeeded before crash and the server's
    /// idempotency cache already expired.
    pub(crate) async fn reconcile_hd_output_via_restore(
        &mut self,
        fed_id: &Hash32,
        tree_id: u32,
        counter: u32,
        expected_amount: u64,
        secret: &Hash32,
        expected_cm: &Hash32,
    ) -> ScrupleResult<HdRestoreOutcome> {
        let fed_rec = self.federation_rec(fed_id)?.clone();
        let tag = derive_hint_tag(secret);
        let all_hints = self.fetch_restore_hints_union(&fed_rec, &[tag]).await?;

        for entry in all_hints {
            if entry.tree_id != tree_id || entry.tag != tag {
                continue;
            }
            let Ok(pt) = decrypt_recovery_hint(secret, &entry.ciphertext) else {
                continue;
            };
            if pt.amount != expected_amount {
                continue;
            }
            let cm = compute_commitment(
                fed_id,
                tree_id,
                pt.amount,
                &pt.lock_hash,
                &compute_note_id(secret),
            )?;
            if cm != *expected_cm {
                continue;
            }
            let nf = compute_nullifier(fed_id, tree_id, &cm, secret);
            let states = self.checkstate_padded(fed_id, tree_id, &[nf]).await?;
            match states.first() {
                Some(NullifierState::Unspent) => {
                    let (path, root) = self
                        .fetch_verified_subtree_path(fed_id, tree_id, entry.leaf_index, &cm, None)
                        .await?;
                    let note = self.insert_unspent_note_if_absent(
                        *fed_id,
                        tree_id,
                        entry.leaf_index,
                        pt.amount,
                        pt.lock_hash,
                        *secret,
                        Some(counter),
                        path,
                        root,
                    );
                    return Ok(HdRestoreOutcome::Recovered(Box::new(note)));
                }
                Some(NullifierState::Spent | NullifierState::Pruned) => {
                    return Ok(HdRestoreOutcome::AlreadySpent);
                }
                _ => {
                    return Err(ScrupleError::InvalidResponse(
                        "inconclusive checkstate for restored HD output note".into(),
                    ));
                }
            }
        }
        Ok(HdRestoreOutcome::NotFound)
    }

    /// Targeted `/v1/restore` probe for a single outgoing send secret (bearer, HTLC, or P2PK)
    /// when a `409/4002` conflict happens after a send swap committed before a crash and the
    /// server's idempotency cache already expired.
    ///
    /// If the outgoing note is still `Unspent` on the mint, reconstructs its `scashA...`
    /// token (including `recipient_lock_desc` when locked) strictly into
    /// `self.state.outgoing_tokens` (`OutgoingTokenStatus::Unclaimed`) so the user can
    /// re-copy, deliver, reclaim, or refund it — NEVER into spendable `self.state.notes`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn reconcile_outgoing_send_via_restore(
        &mut self,
        fed_id: &Hash32,
        tree_id: u32,
        send_counter: Option<u32>,
        expected_amount: u64,
        fee_grains: u64,
        secret: &Hash32,
        expected_lock_hash: &Hash32,
        recipient_lock_desc: Option<&[u8]>,
        expected_cm: &Hash32,
        memo: &str,
        gateway_url: &str,
        suite_id: u8,
    ) -> ScrupleResult<OutgoingRestoreOutcome> {
        let fed_rec = self.federation_rec(fed_id)?.clone();
        let tag = derive_hint_tag(secret);
        let all_hints = self.fetch_restore_hints_union(&fed_rec, &[tag]).await?;

        for entry in all_hints {
            if entry.tree_id != tree_id || entry.tag != tag {
                continue;
            }
            let Ok(pt) = decrypt_recovery_hint(secret, &entry.ciphertext) else {
                continue;
            };
            if pt.amount != expected_amount || pt.lock_hash != *expected_lock_hash {
                continue;
            }
            let cm = compute_commitment(
                fed_id,
                tree_id,
                pt.amount,
                &pt.lock_hash,
                &compute_note_id(secret),
            )?;
            if cm != *expected_cm {
                continue;
            }
            let _ = self
                .fetch_verified_subtree_path(fed_id, tree_id, entry.leaf_index, &cm, None)
                .await?;
            let nf = compute_nullifier(fed_id, tree_id, &cm, secret);
            let states = self.checkstate_padded(fed_id, tree_id, &[nf]).await?;
            match states.first() {
                Some(NullifierState::Spent | NullifierState::Pruned) => {
                    return Ok(OutgoingRestoreOutcome::AlreadySpent);
                }
                Some(NullifierState::Unspent) => {}
                _ => {
                    return Err(ScrupleError::InvalidResponse(
                        "inconclusive checkstate for restored outgoing note".into(),
                    ));
                }
            }
            let nf_hex = hex::encode(nf);
            if self
                .state
                .outgoing_tokens
                .iter()
                .any(|t| t.fed_id == *fed_id && t.nullifiers_hex.iter().any(|h| h == &nf_hex))
            {
                return Ok(OutgoingRestoreOutcome::Recovered);
            }
            let resolved_gw = if gateway_url.is_empty() {
                fed_rec.guardian_urls.first().cloned().unwrap_or_default()
            } else {
                gateway_url.to_string()
            };
            let safe_gateway_url = if resolved_gw.len() <= MAX_URL_LEN {
                resolved_gw
            } else {
                String::new()
            };
            let safe_memo = truncate_utf8_bytes(memo, MAX_MEMO_LEN);
            let encoded = TokenV1 {
                version: TOKEN_VERSION_V1,
                suite_id,
                fed_id: *fed_id,
                gateway_url: safe_gateway_url,
                memo: safe_memo,
                notes: vec![CompactNote {
                    tree_id,
                    leaf_index: entry.leaf_index,
                    amount: pt.amount,
                    secret: *secret,
                    lock_desc: recipient_lock_desc.map(|b| b.to_vec()),
                }],
            }
            .encode_string()?;
            let out_id = self.state.allocate_local_id("out");
            let record = OutgoingTokenRecord {
                id: out_id,
                fed_id: *fed_id,
                amount_grains: pt.amount,
                fee_grains,
                memo: memo.to_string(),
                token: encoded,
                tree_id,
                leaf_indices: vec![entry.leaf_index],
                nullifiers_hex: vec![nf_hex],
                created_at: self.clock.now_secs(),
                status: OutgoingTokenStatus::Unclaimed,
                send_counter,
                has_lock_descriptor: recipient_lock_desc.is_some(),
            };
            self.state.outgoing_tokens.insert(0, record);
            self.state.prune_outgoing_tokens();
            return Ok(OutgoingRestoreOutcome::Recovered);
        }
        Ok(OutgoingRestoreOutcome::NotFound)
    }

    /// Privacy-preserving BIP-39 restore across a joined federation using padded
    /// multiples-of-64 `/v1/restore` batches + multiples-of-32 `/v1/checkstate`,
    /// strictly advancing monotonic HD counters (`max + 1 + 16`) for BOTH owned notes
    /// (`scruple-ecash-secret-v1`) and outgoing sends (`scruple-ecash-send-secret-v1`),
    /// and advancing `mint_claim_counters` using cumulative tree counter sums.
    pub async fn restore_federation(
        &mut self,
        fed_id: &Hash32,
        gap_limit: u32,
    ) -> ScrupleResult<RestoreSummary> {
        let seed = *self.master_seed;
        self.restore_federation_from_seed(fed_id, &seed, gap_limit, true)
            .await
    }

    /// Restore any unspent notes derived under the legacy raw 24-word root seed into the
    /// current wallet (including isolated SIP-0003 sub-seed wallets) without mutating or
    /// colliding with the current sub-seed's monotonic HD counters.
    pub async fn restore_legacy_root_seed(
        &mut self,
        fed_id: &Hash32,
        mnemonic_phrase: &str,
        gap_limit: u32,
    ) -> ScrupleResult<RestoreSummary> {
        let parsed = scruple_cash_core::parse_mnemonic_24(mnemonic_phrase)
            .map_err(|e| ScrupleError::InvalidArgument(format!("24-word mnemonic required: {e}")))?;
        let root_seed = scruple_cash_core::mnemonic_to_master_seed(&parsed, "");
        let advance_local = !self.is_sub_seed();
        self.restore_federation_from_seed(fed_id, &root_seed, gap_limit, advance_local)
            .await
    }

    /// Internal restore implementation parameterized by `scan_seed` so both primary/sub-seed
    /// restores and legacy root-seed sweeps share identical BFT quorum & Merkle verification.
    pub(crate) async fn restore_federation_from_seed(
        &mut self,
        fed_id: &Hash32,
        scan_seed: &[u8; 64],
        gap_limit: u32,
        advance_local_counters: bool,
    ) -> ScrupleResult<RestoreSummary> {
        let gap = gap_limit.max(1);
        let (info, _root) = self.sync_federation(fed_id).await?;
        let fed_rec = self.federation_rec(fed_id)?.clone();
        let gateway_url = fed_rec.guardian_urls.first().cloned().unwrap_or_default();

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
        let mut existing_outgoing_nfs: BTreeSet<String> = self
            .state
            .outgoing_tokens
            .iter()
            .filter(|t| t.fed_id == *fed_id)
            .flat_map(|t| t.nullifiers_hex.iter().cloned())
            .collect();

        let fed_key = hex::encode(fed_id);
        let mut total_hints_found = 0usize;
        let mut unspent_notes_restored = 0usize;
        let mut restored_balance_grains = 0u64;
        let mut unclaimed_sent_tokens_restored = 0usize;
        let mut unclaimed_sent_grains = 0u64;
        let mut next_counters = BTreeMap::new();

        for &tree_id in &tree_ids {
            // ── Scan 1: Owned notes (`scruple-ecash-secret-v1`) ──────────────────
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
                    let secret = derive_note_secret(scan_seed, fed_id, tree_id, c);
                    let tag = derive_hint_tag(&secret);
                    tag_to_counter.insert(tag, (c, *secret));
                    real_tags.push(tag);
                }

                let all_hints = self.fetch_restore_hints_union(&fed_rec, &real_tags).await?;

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

            if advance_local_counters {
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
            } else {
                next_counters.insert(tree_id, self.state.counters.peek(fed_id, tree_id));
            }

            let mut tree_root = None;
            let now_secs = self.clock.now_secs();
            if !candidates.is_empty() {
                let nfs: Vec<Hash32> = candidates.iter().map(|c| c.5).collect();
                // Use quorum-agreed checkstate so a single split-vote nullifier never aborts
                // the whole restore (`SCR-06`): only skip notes where >= M guardians agree
                // they are Spent/Pruned/Pending (matching upstream `scruple-cash-wallet`).
                let states = self
                    .checkstate_quorum_agreed(fed_id, tree_id, &nfs, None)
                    .await?;
                // Fetch ONE verified Merkle root per tree so every restored note in the same
                // 1,024-leaf bucket hits the bounded subtree cache cleanly.
                tree_root = self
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
                let mut failed_subtrees: Vec<String> = Vec::new();
                for ((counter, secret, leaf_index, amount, lock_hash, _), st_opt) in
                    candidates.into_iter().zip(states)
                {
                    if matches!(
                        st_opt,
                        Some(
                            NullifierState::Spent
                                | NullifierState::Pruned
                                | NullifierState::Pending
                        )
                    ) || existing_positions.contains(&(tree_id, leaf_index))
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
                    let mut fetched = None;
                    let mut last_sub_err = None;
                    for retry in 0..3u8 {
                        let known = if retry == 0 { tree_root.as_ref() } else { None };
                        match self
                            .fetch_verified_subtree_path(fed_id, tree_id, leaf_index, &cm, known)
                            .await
                        {
                            Ok(pair) => {
                                fetched = Some(pair);
                                break;
                            }
                            Err(e) => last_sub_err = Some(e),
                        }
                    }
                    if let Some((path, root)) = fetched {
                        let _ = self.insert_unspent_note_if_absent(
                            *fed_id,
                            tree_id,
                            leaf_index,
                            amount,
                            lock_hash,
                            secret,
                            if advance_local_counters {
                                Some(counter)
                            } else {
                                None
                            },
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
                            memo: if self.is_sub_seed() {
                                format!("Restored from sub-seed (tree {tree_id})")
                            } else {
                                format!("Restored from 24-word key (tree {tree_id})")
                            },
                            reference: Some(format!("{tree_id}:{leaf_index}")),
                            counterparty_pubkey: None,
                        });
                        unspent_notes_restored += 1;
                        restored_balance_grains = restored_balance_grains.saturating_add(amount);
                    } else if st_opt.is_some() {
                        let err_msg = last_sub_err
                            .map(|e| e.to_string())
                            .unwrap_or_else(|| "subtree fetch failed".to_string());
                        failed_subtrees.push(format!("tree {tree_id} leaf {leaf_index}: {err_msg}"));
                    }
                }
                if !failed_subtrees.is_empty() {
                    // Save notes already recovered so far, then fail loudly so the caller
                    // never assumes clean completion while unspent notes are missing!
                    let _ = self.save().await;
                    return Err(ScrupleError::InvalidSubtree(format!(
                        "restore discovered {} unspent note(s) whose Merkle subtree could not be verified — please re-run Rescan ({})",
                        failed_subtrees.len(),
                        failed_subtrees.join("; ")
                    )));
                }
            }

            // ── Scan 2: Deterministic outgoing sends (`scruple-ecash-send-secret-v1`) ──
            // Recovers unclaimed outgoing bearer sends strictly into `state.outgoing_tokens`
            // (Outbox for re-copy/1-click reclaim) — NEVER into spendable `state.notes` —
            // while advancing `send_counters` across BOTH bearer and locked outgoing sends.
            let mut next_send_scan = 0u32;
            let mut send_consecutive_misses = 0u32;
            let mut max_send_discovered: Option<u32> = None;
            let mut seen_send_candidates: BTreeSet<(u32, u32)> = BTreeSet::new();
            let mut send_candidates: Vec<(u32, Hash32, u32, u64, Hash32)> = Vec::new();

            while send_consecutive_misses < gap {
                let window = 64u32.min(gap.saturating_sub(send_consecutive_misses).max(1));
                let mut tag_to_send: BTreeMap<HintTag, (u32, Hash32)> = BTreeMap::new();
                let mut real_tags = Vec::with_capacity(window as usize);
                for offset in 0..window {
                    let c = next_send_scan.saturating_add(offset);
                    let secret = derive_send_note_secret(scan_seed, fed_id, tree_id, c);
                    let tag = derive_hint_tag(&secret);
                    tag_to_send.insert(tag, (c, *secret));
                    real_tags.push(tag);
                }

                let all_hints = self.fetch_restore_hints_union(&fed_rec, &real_tags).await?;

                let mut matched = BTreeSet::new();
                for entry in all_hints {
                    if entry.tree_id != tree_id {
                        continue;
                    }
                    if let Some(&(counter, secret)) = tag_to_send.get(&entry.tag)
                        && let Ok(pt) = decrypt_recovery_hint(&secret, &entry.ciphertext)
                        && seen_send_candidates.insert((counter, entry.leaf_index))
                    {
                        let note_id = compute_note_id(&secret);
                        if let Ok(cm) =
                            compute_commitment(fed_id, tree_id, pt.amount, &pt.lock_hash, &note_id)
                        {
                            matched.insert(counter);
                            max_send_discovered =
                                Some(max_send_discovered.map_or(counter, |m| m.max(counter)));
                            total_hints_found += 1;
                            // Locked outgoing notes advance `send_counters` cleanly above,
                            // while bearer outgoing notes are checked & reconstructed into Outbox.
                            if pt.lock_hash == BEARER_LOCK_HASH {
                                let nf = compute_nullifier(fed_id, tree_id, &cm, &secret);
                                send_candidates.push((counter, secret, entry.leaf_index, pt.amount, nf));
                            }
                        }
                    }
                }

                for offset in 0..window {
                    if matched.contains(&next_send_scan.saturating_add(offset)) {
                        send_consecutive_misses = 0;
                    } else {
                        send_consecutive_misses += 1;
                    }
                }
                next_send_scan = next_send_scan.saturating_add(window);
            }

            if advance_local_counters
                && let Some(max_sc) = max_send_discovered
            {
                let _ = self.state.send_counters.record_restored_max(
                    fed_id,
                    tree_id,
                    max_sc,
                    MonotonicCounterTracker::RESTORE_SAFETY_MARGIN,
                )?;
            }

            if !send_candidates.is_empty() {
                let send_nfs: Vec<Hash32> = send_candidates.iter().map(|c| c.4).collect();
                let states = self
                    .checkstate_quorum_agreed(fed_id, tree_id, &send_nfs, None)
                    .await?;
                if tree_root.is_none() {
                    tree_root = self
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
                }
                let mut failed_send_subtrees: Vec<String> = Vec::new();
                for ((counter, secret, leaf_index, amount, nf), st_opt) in
                    send_candidates.into_iter().zip(states)
                {
                    if matches!(
                        st_opt,
                        Some(
                            NullifierState::Spent
                                | NullifierState::Pruned
                                | NullifierState::Pending
                        )
                    ) {
                        continue;
                    }
                    let nf_hex = hex::encode(nf);
                    if existing_outgoing_nfs.contains(&nf_hex) {
                        continue;
                    }
                    let cm = compute_commitment(
                        fed_id,
                        tree_id,
                        amount,
                        &BEARER_LOCK_HASH,
                        &compute_note_id(&secret),
                    )?;
                    let mut verified = false;
                    let mut last_sub_err = None;
                    for retry in 0..3u8 {
                        let known = if retry == 0 { tree_root.as_ref() } else { None };
                        match self
                            .fetch_verified_subtree_path(fed_id, tree_id, leaf_index, &cm, known)
                            .await
                        {
                            Ok(_) => {
                                verified = true;
                                break;
                            }
                            Err(e) => last_sub_err = Some(e),
                        }
                    }
                    if verified {
                        let safe_gateway_url = if gateway_url.len() <= MAX_URL_LEN {
                            gateway_url.clone()
                        } else {
                            String::new()
                        };
                        let restored_memo = format!("Restored unclaimed send (tree {tree_id})");
                        let encoded = TokenV1 {
                            version: TOKEN_VERSION_V1,
                            suite_id: info.suite_id,
                            fed_id: *fed_id,
                            gateway_url: safe_gateway_url,
                            memo: truncate_utf8_bytes(&restored_memo, MAX_MEMO_LEN),
                            notes: vec![CompactNote {
                                tree_id,
                                leaf_index,
                                amount,
                                secret,
                                lock_desc: None,
                            }],
                        }
                        .encode_string()?;
                        let out_id = self.state.allocate_local_id("out");
                        self.state.outgoing_tokens.insert(
                            0,
                            OutgoingTokenRecord {
                                id: out_id,
                                fed_id: *fed_id,
                                amount_grains: amount,
                                fee_grains: 0,
                                memo: restored_memo,
                                token: encoded,
                                tree_id,
                                leaf_indices: vec![leaf_index],
                                nullifiers_hex: vec![nf_hex.clone()],
                                created_at: now_secs,
                                status: OutgoingTokenStatus::Unclaimed,
                                send_counter: if advance_local_counters {
                                    Some(counter)
                                } else {
                                    None
                                },
                                has_lock_descriptor: false,
                            },
                        );
                        existing_outgoing_nfs.insert(nf_hex);
                        unclaimed_sent_tokens_restored += 1;
                        unclaimed_sent_grains = unclaimed_sent_grains.saturating_add(amount);
                    } else if st_opt.is_some() {
                        let err_msg = last_sub_err
                            .map(|e| e.to_string())
                            .unwrap_or_else(|| "subtree fetch failed".to_string());
                        failed_send_subtrees
                            .push(format!("outgoing tree {tree_id} leaf {leaf_index}: {err_msg}"));
                    }
                }
                self.state.prune_outgoing_tokens();
                if !failed_send_subtrees.is_empty() {
                    let _ = self.save().await;
                    return Err(ScrupleError::InvalidSubtree(format!(
                        "restore discovered {} unclaimed outgoing send(s) whose Merkle subtree could not be verified — please re-run Rescan ({})",
                        failed_send_subtrees.len(),
                        failed_send_subtrees.join("; ")
                    )));
                }
            }
        }

        // Advance `mint_claim_counters` past the cumulative restored counter floor across all
        // rotated trees (NOT `max`, which under-advances because `mint_claim_counters` is
        // per-federation rather than per-tree; `SCR-06`).
        if advance_local_counters {
            let restored_claim_floor = next_counters
                .values()
                .copied()
                .fold(0u32, u32::saturating_add);
            if restored_claim_floor > 0 {
                let entry = self
                    .state
                    .mint_claim_counters
                    .entry(fed_key.clone())
                    .or_insert(0);
                if *entry < restored_claim_floor {
                    *entry = restored_claim_floor;
                }
            }
        }

        self.save().await?;
        Ok(RestoreSummary {
            federation_id: fed_key,
            trees_scanned: tree_ids,
            total_hints_found,
            unspent_notes_restored,
            restored_balance_grains,
            unclaimed_sent_tokens_restored,
            unclaimed_sent_grains,
            next_counters,
        })
    }
}
