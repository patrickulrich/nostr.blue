//! SIP-0002 privacy-padded BIP-39 `/v1/restore` multi-guardian union recovery (`P3-2`).

use std::collections::{BTreeMap, BTreeSet};

use scruple_cash_core::{
    compute_commitment, compute_note_id, compute_nullifier, decrypt_recovery_hint, derive_hint_tag,
    derive_note_secret, Hash32, HintTag, MonotonicCounterTracker,
    NullifierState, RestoreRequest, RestoreResponse,
};

use super::engine::*;
use super::state::{
    EcashNote, EcashTxKind, EcashTxRecord,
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
    ) -> ScrupleResult<Option<EcashNote>> {
        let fed_rec = self.federation_rec(fed_id)?.clone();
        let tag = derive_hint_tag(secret);
        let padded_tags = build_padded_restore_batch(&[tag]);
        let restore_req = RestoreRequest {
            hint_tags: padded_tags,
        };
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
                    ScrupleError::InvalidAttestation(
                        "targeted /v1/restore failed to reach >= N-M+1 guardians".into(),
                    )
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
            return Ok(Some(note));
        }
        Ok(None)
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
                let mut failed_subtrees: Vec<String> = Vec::new();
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
                    } else {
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
}
