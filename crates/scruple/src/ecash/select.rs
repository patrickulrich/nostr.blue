//! STARK trace-cliff note selection, max-send/withdraw quotes, soft caps, and HD note derivation (`P3-2`).

use std::collections::BTreeMap;

use scruple_cash_core::{
    compute_commitment, compute_note_id,
    derive_note_secret, encrypt_recovery_hint, Hash32, MeltSpeed,
    MerklePath, BEARER_LOCK_HASH,
    DUST_FLOOR, MAX_SWAP_INPUTS,
};

use super::engine::*;
use super::state::{
    EcashNote, EcashNoteState,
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
    /// accounting for consolidation swaps, federation `min_melt_fee_reserve_grains`
    /// (`1x` for `Batched`, `2x` for `Immediate` per `scruple-mint-fed`), and limits.
    pub fn max_withdrawable_quote(&self, fed_id: &Hash32, speed: MeltSpeed) -> MaxAmountQuote {
        let Ok(rec) = self.federation_rec(fed_id) else {
            return MaxAmountQuote::default();
        };
        let swap_fee = rec.info.fees.swap_fee_grains;
        let melt_reserve = match speed {
            MeltSpeed::Batched => rec.info.fees.min_melt_fee_reserve_grains,
            MeltSpeed::Immediate => rec
                .info
                .fees
                .min_melt_fee_reserve_grains
                .saturating_mul(2),
        };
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

    pub(crate) fn plan_consolidation_overhead(&self, fed_id: &Hash32, active_tree: u32) -> (u64, usize) {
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

    // -----------------------------------------------------------------------
    // Internal Helpers
    // -----------------------------------------------------------------------

    pub(crate) fn enforce_soft_cap(&self, fed_id: &Hash32, incoming_grains: u64) -> ScrupleResult<()> {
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

    pub(crate) fn derive_hd_output(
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
    pub(crate) fn select_unspent_notes(&self, fed_id: &Hash32, needed: u64) -> ScrupleResult<Vec<EcashNote>> {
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

            // 2. Tightest 2-note pair >= needed in O(N log N) two-pointer search (`P1-5`),
            // staying below the 2 -> 3 STARK trace doubling cliff.
            if notes.len() >= 2 {
                notes.sort_by_key(|n| n.amount);
                let mut lo = 0usize;
                let mut hi = notes.len() - 1;
                let mut best_pair: Option<(u64, usize, usize)> = None;
                while lo < hi {
                    let sum = notes[lo].amount.saturating_add(notes[hi].amount);
                    if sum >= needed {
                        let excess = sum - needed;
                        if best_pair.is_none_or(|(best_excess, _, _)| excess < best_excess) {
                            best_pair = Some((excess, lo, hi));
                        }
                        hi -= 1;
                    } else {
                        lo += 1;
                    }
                }
                if let Some((_, i, j)) = best_pair {
                    return Ok(vec![notes[i].clone(), notes[j].clone()]);
                }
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

    pub(crate) fn load_notes_by_ids(&self, ids: &[String]) -> ScrupleResult<Vec<EcashNote>> {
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

    pub(crate) fn set_notes_state(&mut self, ids: &[String], state: EcashNoteState) {
        for n in &mut self.state.notes {
            if ids.contains(&n.id) {
                n.state = state.clone();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_unspent_note_if_absent(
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
}
