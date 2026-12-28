//! Opt-in Trust-Minimized On-Chain Bitcoin Cash Tip Verifier (`kind:9323` & legacy `kind:9735` `#bch-tip`).
//!
//! Security & privacy invariants:
//! - Strictly opt-in: NEVER opens passive Fulcrum connections unless the user has enabled
//!   `rail_ids::BCH_ONCHAIN` or initialized `/bchwallet`.
//! - Proxy-safe: under `is_full_proxy_active()`, only verifies when native SOCKS5h/Tor
//!   tunneling (`feature = "bch_native"`) is available (never leaks clearnet browser WSS).
//! - Resilient to external 1%-fee tips: NEVER gates on untrusted Nostr `amount` tags;
//!   requires `actual_paid_sats >= 546` to the recipient's published CashAddr with zero
//!   DSProof and tallies the EXACT verified on-chain `actual_paid_sats`.
//! - Deduplicates strictly by `(txid, vout)` and binds each `(txid, vout)` to a single
//!   target event (`NBT1` `OP_RETURN` context match > earliest receipt).
//! - O(1) feed reactivity: invalidates ONLY the resolved target's `INTERACTION_REGISTRY` entry
//!   and bumps `VERIFIED_BCH_TIPS_VERSION`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{LazyLock, Mutex};

use dioxus::prelude::*;
use nostr::event::Event;
use nostrblue_protocol::bch_tips::{
    compute_bch_tip_op_return, parse_bch_tip_event, BCH_DUST_FLOOR_SATS,
};
use nostrblue_protocol::wallet_keys::rail_ids;
use serde::{Deserialize, Serialize};

use super::init::verify_bch_payment;
use super::signals::{BchWalletStatus, BchWalletStoreStoreExt, BCH_WALLET};
use crate::stores::{auth_store, settings_store};

const MAX_PENDING_QUEUE: usize = 64;
const MAX_VERIFIED_RECORDS: usize = 2_048;
const MAX_AWAITING_ADDRESS_EVENTS: usize = 128;
const NEGATIVE_COOLDOWN_SECS: u64 = 120;
const UNCONFIRMED_RECHECK_SECS: u64 = 60;
const DEBOUNCE_MS: u32 = 180;

/// Reactive version signal bumped when new BCH tip transactions pass Fulcrum verification
/// (registered in `account_reset::CLEARED_AT_LOGOUT`).
pub static VERIFIED_BCH_TIPS_VERSION: GlobalSignal<u64> = Signal::global(|| 0);

/// Authoritative Fulcrum-verified on-chain BCH tip record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedBchTipRecord {
    pub txid: String,
    pub vout: u32,
    /// Exact verified on-chain satoshis received by recipient (NEVER the untrusted Nostr tag).
    pub paid_sats: u64,
    pub recipient_pubkey: String,
    /// Single bound target event ID (`NBT1` `OP_RETURN` match > earliest receipt).
    pub bound_target_event_id: Option<String>,
    pub confirmed: bool,
    pub op_return_bound: bool,
    pub earliest_receipt_ts: u64,
    /// Verified raw on-chain `OP_RETURN` payload (used to arbitrate competing receipts locally).
    #[serde(default)]
    pub on_chain_op_return: Option<Vec<u8>>,
    /// Wall-clock unix seconds when this record was last verified on Fulcrum.
    #[serde(default)]
    pub last_checked_secs: u64,
}

#[derive(Clone, Debug)]
struct QueuedBchTipVerify {
    txid: String,
    sender_pubkey: String,
    recipient_pubkey: String,
    recipient_addresses: Vec<String>,
    target_event_id: Option<String>,
    target_coordinate: Option<String>,
    receipt_created_at: u64,
}

#[derive(Default)]
struct VerifierState {
    /// Verified tips keyed by `"{txid}:{recipient_pubkey}"`.
    verified: HashMap<String, VerifiedBchTipRecord>,
    verified_order: VecDeque<String>,
    /// Global single-target binding keyed by `"{txid}:{vout}"` -> `(bound_event_id, op_return_bound, earliest_ts)`.
    outpoint_binding: HashMap<String, (Option<String>, bool, u64)>,
    /// Tracks `(target_event_id, txid, vout)` already delta-applied to `INTERACTION_REGISTRY`.
    credited_registry_outpoints: HashSet<(String, String, u32)>,
    /// Candidate tip events parked while recipient CashAddr discovery is in flight.
    awaiting_address: HashMap<String, Vec<Event>>,
    /// Failed/rejected cooldown keyed by `"{txid}:{recipient_pubkey}"` -> `retry_after_secs`.
    failed_until: HashMap<String, u64>,
    pending_queue: VecDeque<QueuedBchTipVerify>,
    in_flight: HashSet<String>,
    worker_scheduled: bool,
}

static VERIFIER_STATE: LazyLock<Mutex<VerifierState>> =
    LazyLock::new(|| Mutex::new(VerifierState::default()));

fn cache_key(txid: &str, recipient_pubkey: &str) -> String {
    format!(
        "{}:{}",
        txid.trim().to_ascii_lowercase(),
        recipient_pubkey.trim().to_ascii_lowercase()
    )
}

fn outpoint_binding_key(txid: &str, vout: u32) -> String {
    format!("{}:{vout}", txid.trim().to_ascii_lowercase())
}

fn persisted_storage_key(pubkey: &str) -> String {
    format!(
        "nostr_blue_bch_verified_tips_{}",
        pubkey.trim().to_ascii_lowercase()
    )
}

/// Returns `true` iff on-chain BCH verification is opted-in for this user AND permitted
/// under the active proxy policy.
pub fn is_bch_verification_enabled() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    if crate::platform::http::is_full_proxy_active() && !cfg!(feature = "bch_native") {
        return false;
    }
    if *BCH_WALLET.resolve().status().peek() == BchWalletStatus::Ready {
        return true;
    }
    let settings = settings_store::SETTINGS.peek();
    settings.payments.enabled
        && settings
            .payments
            .enabled_rails
            .iter()
            .any(|r| r == rail_ids::BCH_ONCHAIN)
}

/// Reactive variant of [`is_bch_verification_enabled`] for Dioxus render/effect
/// contexts so components re-render when the BCH wallet initializes or settings toggle.
pub fn is_bch_verification_enabled_tracked() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    if crate::platform::http::is_full_proxy_active() && !cfg!(feature = "bch_native") {
        return false;
    }
    if *BCH_WALLET.resolve().status().read() == BchWalletStatus::Ready {
        return true;
    }
    let settings = settings_store::SETTINGS.read();
    settings.payments.enabled
        && settings
            .payments
            .enabled_rails
            .iter()
            .any(|r| r == rail_ids::BCH_ONCHAIN)
}

/// Hydrate previously verified BCH tips for `pubkey` from local storage.
pub fn load_persisted_verified_tips(pubkey: &str) {
    let records: Vec<VerifiedBchTipRecord> =
        crate::platform::storage::get(&persisted_storage_key(pubkey)).unwrap_or_default();
    if records.is_empty() {
        return;
    }
    let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
    for rec in records.into_iter().take(MAX_VERIFIED_RECORDS) {
        let key = cache_key(&rec.txid, &rec.recipient_pubkey);
        let op_key = outpoint_binding_key(&rec.txid, rec.vout);
        st.outpoint_binding.insert(
            op_key,
            (
                rec.bound_target_event_id.clone(),
                rec.op_return_bound,
                rec.earliest_receipt_ts,
            ),
        );
        if !st.verified.contains_key(&key) {
            st.verified_order.push_back(key.clone());
        }
        st.verified.insert(key, rec);
    }
}

fn persist_verified_tips_for_active_account(st: &VerifierState) {
    let Some(pk) = auth_store::get_pubkey() else {
        return;
    };
    // Only persist confirmed on-chain tips permanently; 0-conf tips stay in-memory
    // during the session and re-verify on reload until confirmed (preventing permanent
    // crediting of a later double-spent 0-conf tip).
    let list: Vec<&VerifiedBchTipRecord> = st
        .verified_order
        .iter()
        .filter_map(|k| st.verified.get(k))
        .filter(|rec| rec.confirmed)
        .collect();
    let _ = crate::platform::storage::set(&persisted_storage_key(&pk), &list);
}

/// Evaluate optional `"NBT1"` `OP_RETURN` context binding:
/// - `Some(true)`: transaction carries `"NBT1"` and matches `(recipient, target_event_id, target_coordinate)`
/// - `Some(false)`: transaction has no `OP_RETURN` or a non-`NBT1` `OP_RETURN` (external wallet tip)
/// - `None`: transaction carries an `"NBT1"` commitment for a DIFFERENT target — MUST REJECT!
pub(crate) fn evaluate_nbt1_binding(
    op_return: Option<&[u8]>,
    recipient_pubkey: &str,
    target_event_id: Option<&str>,
    target_coordinate: Option<&str>,
) -> Option<bool> {
    let Some(bytes) = op_return else {
        return Some(false);
    };
    if !bytes.starts_with(b"NBT1") {
        return Some(false);
    }
    let expected =
        compute_bch_tip_op_return(recipient_pubkey, target_event_id, target_coordinate).ok()?;
    if bytes == expected.as_slice() {
        Some(true)
    } else {
        None
    }
}

/// Park candidate tip events whose recipient CashAddr is still being fetched so they
/// automatically enter Fulcrum verification as soon as discovery completes.
pub fn park_tip_events_awaiting_address(recipient_pubkey: &str, events: &[Event]) {
    if events.is_empty() || !is_bch_verification_enabled() {
        return;
    }
    let pk = recipient_pubkey.trim().to_ascii_lowercase();
    if pk.len() != 64 {
        return;
    }
    let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let total: usize = st.awaiting_address.values().map(Vec::len).sum();
    if total >= MAX_AWAITING_ADDRESS_EVENTS {
        return;
    }
    let entry = st.awaiting_address.entry(pk).or_default();
    let mut remaining = MAX_AWAITING_ADDRESS_EVENTS.saturating_sub(total);
    for ev in events {
        if remaining == 0 {
            break;
        }
        if !entry.iter().any(|existing| existing.id == ev.id) {
            entry.push(ev.clone());
            remaining -= 1;
        }
    }
}

/// Drain any parked tip events for `recipient_pubkey` once their CashAddrs have been resolved
/// and immediately enqueue them for Fulcrum verification.
pub fn drain_tip_events_for_resolved_address(recipient_pubkey: &str, addresses: &[String]) {
    if addresses.is_empty() {
        return;
    }
    let pk = recipient_pubkey.trim().to_ascii_lowercase();
    let parked = {
        let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
        st.awaiting_address.remove(&pk).unwrap_or_default()
    };
    if parked.is_empty() {
        return;
    }
    let pairs: Vec<(Event, Vec<String>)> = parked
        .into_iter()
        .map(|ev| (ev, addresses.to_vec()))
        .collect();
    enqueue_bch_tip_verification(&pairs);
}

/// Clear all in-memory verifier caches and reset reactive version signal on logout.
pub fn clear_verifier_caches() {
    let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
    *st = VerifierState::default();
    if dioxus::core::Runtime::try_current().is_some() {
        *VERIFIED_BCH_TIPS_VERSION.write() = 0;
    }
}

/// Synchronous lookup of a verified BCH tip record for `(txid, recipient_pubkey)`.
///
/// If `target_event_id` is supplied, strictly requires the verified record to be bound to
/// that exact note ID so neither cross-note nor profile-tip (`None`) replays are possible.
pub fn get_verified_bch_tip(
    txid: &str,
    recipient_pubkey: &str,
    target_event_id: Option<&str>,
) -> Option<VerifiedBchTipRecord> {
    let key = cache_key(txid, recipient_pubkey);
    let st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let rec = st.verified.get(&key)?.clone();
    if let Some(req_target) = target_event_id {
        match rec.bound_target_event_id {
            Some(ref bound) if bound.eq_ignore_ascii_case(req_target) => {}
            _ => return None,
        }
    }
    Some(rec)
}

/// Immediately record a tip that THIS client just broadcast on-chain so the sender sees
/// instant optimistic verification on the tipped NoteCard.
pub fn record_locally_sent_verified_tip(
    txid: &str,
    vout: u32,
    paid_sats: u64,
    recipient_pubkey: &str,
    target_event_id: Option<&str>,
    is_public_sender: bool,
) {
    let norm_txid = txid.trim().to_ascii_lowercase();
    let norm_pk = recipient_pubkey.trim().to_ascii_lowercase();
    let bound_eid = target_event_id.map(|s| s.trim().to_ascii_lowercase());
    let now = crate::platform::timestamp::now_secs();
    let rec = VerifiedBchTipRecord {
        txid: norm_txid.clone(),
        vout,
        paid_sats,
        recipient_pubkey: norm_pk.clone(),
        bound_target_event_id: bound_eid.clone(),
        confirmed: false,
        op_return_bound: true,
        earliest_receipt_ts: now,
        on_chain_op_return: None,
        last_checked_secs: now,
    };
    let should_apply_delta = {
        let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
        insert_verified_record(&mut st, rec);
        bound_eid
            .as_ref()
            .is_some_and(|eid| st.credited_registry_outpoints.insert((eid.clone(), norm_txid, vout)))
    };
    bump_verified_version_and_update_registry(
        bound_eid.as_deref(),
        should_apply_delta.then_some((paid_sats, is_public_sender)),
    );
}

/// Queue parsed BCH tip events (`kind:9323` or legacy `kind:9735` `#bch-tip`) for
/// background Fulcrum verification. Non-blocking; no-ops if BCH is not opted-in.
pub fn enqueue_bch_tip_verification(events: &[(Event, Vec<String>)]) {
    if events.is_empty() || !is_bch_verification_enabled() {
        return;
    }
    let now = crate::platform::timestamp::now_secs();
    let mut should_spawn = false;
    let mut superseded_updates: Vec<(Option<String>, Option<String>, u64, bool)> = Vec::new();

    {
        let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
        for (ev, addrs) in events {
            if addrs.is_empty() {
                continue;
            }
            let Ok(parsed) = parse_bch_tip_event(ev) else {
                continue;
            };
            let key = cache_key(&parsed.txid, &parsed.recipient_pubkey);

            if let Some(existing) = st.verified.get(&key).cloned() {
                // Arbitrate competing receipts locally if this event has higher precedence
                // (`NBT1` match > earliest receipt) without needing an extra Fulcrum RPC!
                let cand_target = parsed
                    .target_event_id
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase());
                if cand_target != existing.bound_target_event_id
                    && let Some(cand_op_bound) = evaluate_nbt1_binding(
                        existing.on_chain_op_return.as_deref(),
                        &parsed.recipient_pubkey,
                        cand_target.as_deref(),
                        parsed.target_coordinate.as_deref(),
                    )
                {
                    let new_wins = (cand_op_bound && !existing.op_return_bound)
                        || (cand_op_bound == existing.op_return_bound
                            && parsed.created_at < existing.earliest_receipt_ts);
                    if new_wins {
                        let old_target = existing.bound_target_event_id.clone();
                        let mut updated = existing.clone();
                        updated.bound_target_event_id = cand_target.clone();
                        updated.op_return_bound = cand_op_bound;
                        updated.earliest_receipt_ts = parsed.created_at;
                        let is_me = auth_store::get_pubkey().is_some_and(|me| {
                            me.eq_ignore_ascii_case(&ev.pubkey.to_hex())
                        });
                        if let Some(ref eid) = cand_target {
                            st.credited_registry_outpoints.insert((
                                eid.clone(),
                                updated.txid.clone(),
                                updated.vout,
                            ));
                        }
                        insert_verified_record(&mut st, updated.clone());
                        persist_verified_tips_for_active_account(&st);
                        superseded_updates.push((old_target, cand_target, updated.paid_sats, is_me));
                    }
                }

                // Re-check unconfirmed 0-conf tips after cooldown to promote to confirmed or catch DSProofs.
                let needs_recheck = !existing.confirmed
                    && now >= existing.last_checked_secs.saturating_add(UNCONFIRMED_RECHECK_SECS);
                let target_norm = parsed
                    .target_event_id
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase());
                let req_key = format!(
                    "{}:{}",
                    key,
                    target_norm.as_deref().unwrap_or("*")
                );
                if !needs_recheck || st.in_flight.contains(&req_key) {
                    continue;
                }
            }

            let target_norm = parsed
                .target_event_id
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase());
            // Key in-flight & negative cooldown by `(txid, recipient, target_event_id)` so a
            // spoofed `kind:9323` targeting Note B cannot DoS-block a legitimate NBT1 tip on Note A.
            let req_key = format!("{}:{}", key, target_norm.as_deref().unwrap_or("*"));
            if st.in_flight.contains(&req_key) {
                continue;
            }
            if st
                .failed_until
                .get(&req_key)
                .is_some_and(|&until| now < until)
            {
                continue;
            }
            if st.pending_queue.len() >= MAX_PENDING_QUEUE {
                break;
            }
            st.in_flight.insert(req_key);
            st.pending_queue.push_back(QueuedBchTipVerify {
                txid: parsed.txid,
                sender_pubkey: ev.pubkey.to_hex(),
                recipient_pubkey: parsed.recipient_pubkey,
                recipient_addresses: addrs.clone(),
                target_event_id: target_norm,
                target_coordinate: parsed.target_coordinate,
                receipt_created_at: parsed.created_at,
            });
        }
        if !st.pending_queue.is_empty() && !st.worker_scheduled {
            st.worker_scheduled = true;
            should_spawn = true;
        }
    }

    for (old_t, new_t, paid_sats, is_me) in superseded_updates {
        if let Some(ref old_eid) = old_t
            && let Some(port) = crate::lifecycle::engagement_port()
        {
            port.invalidate_interaction_counts(old_eid);
        }
        bump_verified_version_and_update_registry(new_t.as_deref(), Some((paid_sats, is_me)));
    }

    if should_spawn {
        let session_gen = auth_store::session_generation();
        crate::platform::spawn::spawn_forever_catch_unwind("bch_tip_verifier", async move {
            crate::platform::timer::sleep_ms(DEBOUNCE_MS).await;
            run_verifier_queue(session_gen).await;
        });
    }
}

async fn run_verifier_queue(session_gen: u64) {
    loop {
        if !auth_store::session_current(session_gen) {
            let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
            st.worker_scheduled = false;
            st.pending_queue.clear();
            st.in_flight.clear();
            break;
        }
        let next_item = {
            let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
            match st.pending_queue.pop_front() {
                Some(item) => Some(item),
                None => {
                    st.worker_scheduled = false;
                    None
                }
            }
        };
        let Some(item) = next_item else {
            break;
        };

        let key = cache_key(&item.txid, &item.recipient_pubkey);
        let req_key = format!(
            "{}:{}",
            key,
            item.target_event_id.as_deref().unwrap_or("*")
        );
        // Verify on-chain payment >= 546 sats (NEVER gating on untrusted Nostr `amount` tag!).
        let ver_result = verify_bch_payment(
            &item.txid,
            &item.recipient_addresses,
            BCH_DUST_FLOOR_SATS,
            None,
            false,
        )
        .await;

        if !auth_store::session_current(session_gen) {
            break;
        }

        let now = crate::platform::timestamp::now_secs();
        let mut verified_target_to_invalidate: Option<String> = None;
        let mut superseded_prev_target: Option<String> = None;
        let mut delta_to_apply: Option<(u64, bool)> = None;
        let mut newly_verified = false;
        let mut revoked_target: Option<String> = None;

        {
            let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
            st.in_flight.remove(&req_key);

            match ver_result {
                Ok(ver) if ver.double_spend_detected => {
                    // Fail closed: revoke any previously cached unconfirmed record if a DSProof appeared!
                    if let Some(old) = st.verified.remove(&key) {
                        st.outpoint_binding
                            .remove(&outpoint_binding_key(&old.txid, old.vout));
                        if let Some(ref eid) = old.bound_target_event_id {
                            st.credited_registry_outpoints
                                .remove(&(eid.clone(), old.txid.clone(), old.vout));
                        }
                        revoked_target = old.bound_target_event_id;
                    }
                    st.failed_until
                        .insert(req_key, now.saturating_add(NEGATIVE_COOLDOWN_SECS));
                }
                Ok(ver) if ver.paid_sats >= BCH_DUST_FLOOR_SATS => {
                    // Strictly reject mismatched `"NBT1"` OP_RETURN commitments!
                    let Some(op_return_bound) = evaluate_nbt1_binding(
                        ver.op_return_data.as_deref(),
                        &item.recipient_pubkey,
                        item.target_event_id.as_deref(),
                        item.target_coordinate.as_deref(),
                    ) else {
                        st.failed_until
                            .insert(req_key, now.saturating_add(NEGATIVE_COOLDOWN_SECS));
                        continue;
                    };

                    // Enforce single-target binding per `(txid, vout)`:
                    // NBT1 OP_RETURN match > earliest receipt timestamp.
                    let op_key = outpoint_binding_key(&ver.txid, ver.matched_vout);
                    let mut final_bound_target = item.target_event_id.clone();
                    let mut final_op_bound = op_return_bound;
                    let mut final_ts = item.receipt_created_at;

                    if let Some((prev_target, prev_op, prev_ts)) = st.outpoint_binding.get(&op_key) {
                        let new_wins = (op_return_bound && !*prev_op)
                            || (op_return_bound == *prev_op && item.receipt_created_at < *prev_ts);
                        if !new_wins {
                            final_bound_target = prev_target.clone();
                            final_op_bound = *prev_op;
                            final_ts = *prev_ts;
                        } else if *prev_target != final_bound_target {
                            superseded_prev_target = prev_target.clone();
                            if let Some(ref old_eid) = superseded_prev_target {
                                st.credited_registry_outpoints.remove(&(
                                    old_eid.clone(),
                                    ver.txid.clone(),
                                    ver.matched_vout,
                                ));
                            }
                        }
                    }

                    let rec = VerifiedBchTipRecord {
                        txid: ver.txid.clone(),
                        vout: ver.matched_vout,
                        paid_sats: ver.paid_sats,
                        recipient_pubkey: item.recipient_pubkey.clone(),
                        bound_target_event_id: final_bound_target.clone(),
                        confirmed: ver.confirmed,
                        op_return_bound: final_op_bound,
                        earliest_receipt_ts: final_ts,
                        on_chain_op_return: ver.op_return_data,
                        last_checked_secs: now,
                    };
                    if let Some(ref eid) = final_bound_target
                        && st.credited_registry_outpoints.insert((
                            eid.clone(),
                            ver.txid.clone(),
                            ver.matched_vout,
                        ))
                    {
                        let is_me = auth_store::get_pubkey()
                            .is_some_and(|me| me.eq_ignore_ascii_case(&item.sender_pubkey));
                        delta_to_apply = Some((ver.paid_sats, is_me));
                    }
                    insert_verified_record(&mut st, rec);
                    persist_verified_tips_for_active_account(&st);
                    verified_target_to_invalidate = final_bound_target;
                    newly_verified = true;
                }
                _ => {
                    let retry_after = now.saturating_add(NEGATIVE_COOLDOWN_SECS);
                    st.failed_until.insert(req_key, retry_after);
                }
            }
        }

        if let Some(prev_eid) = superseded_prev_target
            && let Some(port) = crate::lifecycle::engagement_port()
        {
            port.invalidate_interaction_counts(&prev_eid);
        }
        if let Some(revoked_eid) = revoked_target {
            if let Some(port) = crate::lifecycle::engagement_port() { port.invalidate_interaction_counts(&revoked_eid); }
            bump_verified_version_and_update_registry(Some(&revoked_eid), None);
        }
        if newly_verified {
            bump_verified_version_and_update_registry(
                verified_target_to_invalidate.as_deref(),
                delta_to_apply,
            );
        }
    }
}

fn insert_verified_record(st: &mut VerifierState, rec: VerifiedBchTipRecord) {
    let key = cache_key(&rec.txid, &rec.recipient_pubkey);
    let op_key = outpoint_binding_key(&rec.txid, rec.vout);
    st.outpoint_binding.insert(
        op_key,
        (
            rec.bound_target_event_id.clone(),
            rec.op_return_bound,
            rec.earliest_receipt_ts,
        ),
    );
    if !st.verified.contains_key(&key) {
        st.verified_order.push_back(key.clone());
    }
    st.verified.insert(key, rec);
    while st.verified_order.len() > MAX_VERIFIED_RECORDS {
        if let Some(oldest) = st.verified_order.pop_front() {
            st.verified.remove(&oldest);
        }
    }
}

fn bump_verified_version_and_update_registry(
    target_event_id: Option<&str>,
    delta: Option<(u64, bool)>,
) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let next = VERIFIED_BCH_TIPS_VERSION.peek().wrapping_add(1);
    *VERIFIED_BCH_TIPS_VERSION.write() = next;
    if let Some(eid) = target_event_id {
        if let Some(port) = crate::lifecycle::engagement_port() { port.invalidate_interaction_counts(eid); }
        if let Some((paid_sats, is_current_user)) = delta {
            let inc = crate::services::interaction_counts::InteractionCounts {
                bch_tips: 1,
                bch_tip_sats: paid_sats,
                ..Default::default()
            };
            crate::hooks::use_global_interaction::apply_global_interaction_delta(
                eid,
                &inc,
                nostr::event::Kind::Custom(nostrblue_protocol::bch_tips::KIND_BCH_TIP),
                None,
                is_current_user,
                None,
                false,
                None,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nbt1_binding_rejects_mismatched_target_and_accepts_external_non_nbt1() {
        let recipient = "aa".repeat(32);
        let note_a = "11".repeat(32);
        let note_b = "22".repeat(32);
        let nbt1_a = compute_bch_tip_op_return(&recipient, Some(&note_a), None).unwrap();

        // Exact NBT1 match -> Some(true)
        assert_eq!(
            evaluate_nbt1_binding(Some(&nbt1_a), &recipient, Some(&note_a), None),
            Some(true)
        );
        // Mismatched NBT1 target -> None (strict rejection!)
        assert_eq!(
            evaluate_nbt1_binding(Some(&nbt1_a), &recipient, Some(&note_b), None),
            None
        );
        // Profile target vs note NBT1 -> None (strict rejection!)
        assert_eq!(
            evaluate_nbt1_binding(Some(&nbt1_a), &recipient, None, None),
            None
        );
        // No OP_RETURN or external non-NBT1 OP_RETURN -> Some(false)
        assert_eq!(
            evaluate_nbt1_binding(None, &recipient, Some(&note_a), None),
            Some(false)
        );
        assert_eq!(
            evaluate_nbt1_binding(Some(b"MEMOhello"), &recipient, Some(&note_a), None),
            Some(false)
        );
    }

    #[test]
    fn profile_tip_never_replays_onto_note_target() {
        let txid = "cc".repeat(32);
        let recipient = "dd".repeat(32);
        let note_a = "ee".repeat(32);
        {
            let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
            insert_verified_record(
                &mut st,
                VerifiedBchTipRecord {
                    txid: txid.clone(),
                    vout: 0,
                    paid_sats: 10_000,
                    recipient_pubkey: recipient.clone(),
                    bound_target_event_id: None, // profile tip
                    confirmed: true,
                    op_return_bound: false,
                    earliest_receipt_ts: 1_700_000_000,
                    on_chain_op_return: None,
                    last_checked_secs: 1_700_000_000,
                },
            );
        }
        // Profile lookup (`None`) succeeds
        assert!(get_verified_bch_tip(&txid, &recipient, None).is_some());
        // Note lookup (`Some(note_a)`) MUST fail closed!
        assert!(get_verified_bch_tip(&txid, &recipient, Some(&note_a)).is_none());
        // Clean up static state for other tests
        let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
        st.verified.remove(&cache_key(&txid, &recipient));
    }
}
