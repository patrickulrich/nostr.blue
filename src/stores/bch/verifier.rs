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
const NEGATIVE_COOLDOWN_SECS: u64 = 120;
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
}

#[derive(Clone, Debug)]
struct QueuedBchTipVerify {
    txid: String,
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
    if dioxus_core::Runtime::try_current().is_none() {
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
    let list: Vec<&VerifiedBchTipRecord> = st
        .verified_order
        .iter()
        .filter_map(|k| st.verified.get(k))
        .collect();
    let _ = crate::platform::storage::set(&persisted_storage_key(&pk), &list);
}

/// Clear all in-memory verifier caches and reset reactive version signal on logout.
pub fn clear_verifier_caches() {
    let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
    *st = VerifierState::default();
    if dioxus_core::Runtime::try_current().is_some() {
        *VERIFIED_BCH_TIPS_VERSION.write() = 0;
    }
}

/// Synchronous lookup of a verified BCH tip record for `(txid, recipient_pubkey)`.
///
/// If `target_event_id` is supplied, enforces single-target outpoint binding so one
/// on-chain `(txid, vout)` can never be replayed across multiple notes.
pub fn get_verified_bch_tip(
    txid: &str,
    recipient_pubkey: &str,
    target_event_id: Option<&str>,
) -> Option<VerifiedBchTipRecord> {
    let key = cache_key(txid, recipient_pubkey);
    let st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let rec = st.verified.get(&key)?.clone();
    if let Some(req_target) = target_event_id
        && let Some(ref bound) = rec.bound_target_event_id
        && !bound.eq_ignore_ascii_case(req_target)
    {
        return None;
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
    };
    {
        let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
        insert_verified_record(&mut st, rec);
        persist_verified_tips_for_active_account(&st);
    }
    bump_verified_version_and_invalidate(bound_eid.as_deref());
}

/// Queue parsed BCH tip events (`kind:9323` or legacy `kind:9735` `#bch-tip`) for
/// background Fulcrum verification. Non-blocking; no-ops if BCH is not opted-in.
pub fn enqueue_bch_tip_verification(events: &[(Event, Vec<String>)]) {
    if events.is_empty() || !is_bch_verification_enabled() {
        return;
    }
    let now = crate::platform::timestamp::now_secs();
    let mut should_spawn = false;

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
            if st.verified.contains_key(&key) || st.in_flight.contains(&key) {
                continue;
            }
            if st
                .failed_until
                .get(&key)
                .is_some_and(|&until| now < until)
            {
                continue;
            }
            if st.pending_queue.len() >= MAX_PENDING_QUEUE {
                break;
            }
            st.in_flight.insert(key);
            st.pending_queue.push_back(QueuedBchTipVerify {
                txid: parsed.txid,
                recipient_pubkey: parsed.recipient_pubkey,
                recipient_addresses: addrs.clone(),
                target_event_id: parsed.target_event_id,
                target_coordinate: parsed.target_coordinate,
                receipt_created_at: parsed.created_at,
            });
        }
        if !st.pending_queue.is_empty() && !st.worker_scheduled {
            st.worker_scheduled = true;
            should_spawn = true;
        }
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
        // Verify on-chain payment >= 546 sats (NEVER gating on untrusted Nostr `amount` tag!).
        let ver_result = verify_bch_payment(
            &item.txid,
            &item.recipient_addresses,
            BCH_DUST_FLOOR_SATS,
            false,
        )
        .await;

        if !auth_store::session_current(session_gen) {
            break;
        }

        let mut verified_target_to_invalidate: Option<String> = None;
        let mut newly_verified = false;
        {
            let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
            st.in_flight.remove(&key);

            match ver_result {
                Ok(ver) if !ver.double_spend_detected && ver.paid_sats >= BCH_DUST_FLOOR_SATS => {
                    // Check optional NBT1 OP_RETURN context binding match.
                    let op_return_bound = if let Some(ref op_bytes) = ver.op_return_data {
                        compute_bch_tip_op_return(
                            &item.recipient_pubkey,
                            item.target_event_id.as_deref(),
                            item.target_coordinate.as_deref(),
                        )
                        .is_ok_and(|expected| op_bytes.as_slice() == expected.as_slice())
                    } else {
                        false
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
                        }
                    }

                    let rec = VerifiedBchTipRecord {
                        txid: ver.txid,
                        vout: ver.matched_vout,
                        paid_sats: ver.paid_sats,
                        recipient_pubkey: item.recipient_pubkey.clone(),
                        bound_target_event_id: final_bound_target.clone(),
                        confirmed: ver.confirmed,
                        op_return_bound: final_op_bound,
                        earliest_receipt_ts: final_ts,
                    };
                    insert_verified_record(&mut st, rec);
                    persist_verified_tips_for_active_account(&st);
                    verified_target_to_invalidate = final_bound_target;
                    newly_verified = true;
                }
                _ => {
                    let retry_after =
                        crate::platform::timestamp::now_secs().saturating_add(NEGATIVE_COOLDOWN_SECS);
                    st.failed_until.insert(key, retry_after);
                }
            }
        }

        if newly_verified {
            bump_verified_version_and_invalidate(verified_target_to_invalidate.as_deref());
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

fn bump_verified_version_and_invalidate(target_event_id: Option<&str>) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    let next = VERIFIED_BCH_TIPS_VERSION.peek().wrapping_add(1);
    *VERIFIED_BCH_TIPS_VERSION.write() = next;
    if let Some(eid) = target_event_id {
        crate::services::aggregation::invalidate_interaction_counts(eid);
    }
}
