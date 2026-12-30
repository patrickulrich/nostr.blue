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
    compute_bch_tip_op_return, parse_bch_tip_event, parse_cashaddr_mainnet, BCH_DUST_FLOOR_SATS,
};
use nostrblue_protocol::wallet_keys::rail_ids;
use serde::{Deserialize, Serialize};

use super::init::verify_bch_payment_with_vout;
use super::signals::{BchWalletStatus, BchWalletStoreStoreExt, BCH_WALLET};
use crate::stores::{auth_store, settings_store};

const MAX_PENDING_QUEUE: usize = 64;
const MAX_VERIFIED_RECORDS: usize = 2_048;
const MAX_DSPROOF_REVOKED: usize = 512;
const MAX_AWAITING_ADDRESS_EVENTS: usize = 128;
const NEGATIVE_COOLDOWN_SECS: u64 = 120;
const UNCONFIRMED_RECHECK_SECS: u64 = 60;
const DEBOUNCE_MS: u32 = 180;
/// Maximum allowed clock skew for future-dated Nostr tip receipts.
const MAX_FUTURE_RECEIPT_SKEW_SECS: u64 = 600;
/// Maximum age of a confirmed non-`NBT1` transaction relative to its receipt (blocks historical tx replay).
const NON_NBT1_MAX_TX_AGE_SECS: u64 = 7_200;
/// Maximum allowed backdating of a confirmed non-`NBT1` receipt before its block timestamp
/// (8h: absorbs BCHN's +2h legal header timestamp drift plus slow inter-block confirmation delays).
const NON_NBT1_MAX_BACKDATE_SECS: u64 = 28_800;
/// Maximum allowed staleness of a 0-conf tip receipt before verification time (2h).
const ZERO_CONF_MAX_AGE_SECS: u64 = 7_200;
/// Maximum allowed backdating of an `NBT1`-bound receipt before its on-chain block time.
const NBT1_MAX_BACKDATE_SECS: u64 = 86_400;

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
    /// On-chain block header timestamp when confirmed (used to reject historical non-`NBT1` replays).
    #[serde(default)]
    pub block_time: Option<u64>,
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
    expected_vout: Option<u32>,
    sender_pubkey: String,
    recipient_pubkey: String,
    recipient_addresses: Vec<String>,
    target_event_id: Option<String>,
    target_coordinate: Option<String>,
    receipt_created_at: u64,
}

#[derive(Default)]
struct VerifierState {
    /// Verified tips keyed by `"{txid}:{vout}:{recipient_pubkey}"` so multi-output
    /// transactions paying the same recipient across distinct `vout`s never collide.
    verified: HashMap<String, VerifiedBchTipRecord>,
    verified_order: VecDeque<String>,
    /// Secondary index mapping `"{txid}:{recipient_pubkey}"` -> list of `verified` keys.
    verified_by_tx_recipient: HashMap<String, Vec<String>>,
    /// Recipient-scoped single-target binding keyed by `"{txid}:{vout}:{recipient_pubkey}"`
    /// -> `(bound_event_id, op_return_bound, earliest_ts)`.
    outpoint_binding: HashMap<String, (Option<String>, bool, u64)>,
    /// Bounded cache of `"{txid}:{recipient_pubkey}"` keys where Fulcrum reported a DSProof.
    dsproof_revoked: HashSet<String>,
    dsproof_revoked_order: VecDeque<String>,
    /// Tracks `(target_event_id, txid, vout)` already delta-applied to `INTERACTION_REGISTRY`.
    credited_registry_outpoints: HashSet<(String, String, u32)>,
    /// Candidate tip events parked while recipient CashAddr discovery is in flight.
    awaiting_address: HashMap<String, Vec<Event>>,
    /// Failed/rejected cooldown keyed by `"{txid}:{recipient}:{vout_or_*}:{target_or_*}"` -> `retry_after_secs`.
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

fn outpoint_binding_key(txid: &str, vout: u32, recipient_pubkey: &str) -> String {
    format!(
        "{}:{vout}:{}",
        txid.trim().to_ascii_lowercase(),
        recipient_pubkey.trim().to_ascii_lowercase()
    )
}

fn request_key(
    tx_recipient_key: &str,
    expected_vout: Option<u32>,
    target_event_id: Option<&str>,
) -> String {
    let vout_tag = expected_vout
        .map(|v| v.to_string())
        .unwrap_or_else(|| "*".to_string());
    format!(
        "{tx_recipient_key}:{vout_tag}:{}",
        target_event_id.unwrap_or("*")
    )
}

fn record_dsproof_revoked(st: &mut VerifierState, txid: &str, recipient_pubkey: &str) {
    let key = cache_key(txid, recipient_pubkey);
    if st.dsproof_revoked.insert(key.clone()) {
        st.dsproof_revoked_order.push_back(key);
        while st.dsproof_revoked_order.len() > MAX_DSPROOF_REVOKED {
            if let Some(oldest) = st.dsproof_revoked_order.pop_front() {
                st.dsproof_revoked.remove(&oldest);
            }
        }
    }
}

fn apply_dsproof_revocation(
    st: &mut VerifierState,
    txid: &str,
    recipient_pubkey: &str,
) -> Vec<String> {
    record_dsproof_revoked(st, txid, recipient_pubkey);
    let key = cache_key(txid, recipient_pubkey);
    let mut revoked_targets = Vec::new();
    if let Some(op_keys) = st.verified_by_tx_recipient.remove(&key) {
        for op_key in op_keys {
            if let Some(old) = st.verified.remove(&op_key) {
                st.outpoint_binding.remove(&outpoint_binding_key(
                    &old.txid,
                    old.vout,
                    &old.recipient_pubkey,
                ));
                if let Some(eid) = old.bound_target_event_id {
                    remove_credited_outpoint_if_unused(st, &eid, &old.txid, old.vout);
                    revoked_targets.push(eid);
                }
            }
        }
        st.verified_order.retain(|k| st.verified.contains_key(k));
    }
    revoked_targets
}

fn remove_credited_outpoint_if_unused(
    st: &mut VerifierState,
    target_event_id: &str,
    txid: &str,
    vout: u32,
) {
    let still_bound = st.verified.values().any(|rec| {
        rec.vout == vout
            && rec.txid.eq_ignore_ascii_case(txid)
            && rec
                .bound_target_event_id
                .as_deref()
                .is_some_and(|eid| eid.eq_ignore_ascii_case(target_event_id))
    });
    if !still_bound {
        st.credited_registry_outpoints.remove(&(
            target_event_id.trim().to_ascii_lowercase(),
            txid.trim().to_ascii_lowercase(),
            vout,
        ));
    }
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
        insert_verified_record(&mut st, rec);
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

/// Compute the lowest valid script-accurate dust floor across a recipient's published CashAddrs
/// (`540` for P2SH20, `546` for P2PKH, `576` for P2SH32), falling back to `546` if none parse.
fn min_dust_floor_for_addresses(addresses: &[String]) -> u64 {
    addresses
        .iter()
        .filter_map(|a| parse_cashaddr_mainnet(a).ok().map(|d| d.dust_floor_sats()))
        .min()
        .unwrap_or(BCH_DUST_FLOOR_SATS)
}

/// Validate temporal consistency between a Nostr tip receipt's `created_at` and the
/// on-chain transaction timestamp:
/// - Rejects future-dated receipts (`created_at > now + 10 min`).
/// - For non-`NBT1` tips (external wallet transfers lacking target commitment):
///   - Confirmed transactions MUST have a known `block_time`: receipts cannot be more than
///     `2h` AFTER `block_time` (blocking historical tx replay), nor more than `8h` BEFORE
///     `block_time` (absorbing BCHN's +2h legal miner clock drift + slow confirmation variance).
///   - Unconfirmed (0-conf) transactions MUST NOT carry a `receipt_created_at` backdated more
///     than `2h` before verification time.
/// - For cryptographically target-bound `NBT1` tips: historical confirmed tips are allowed,
///   while receipts backdated wildly before the transaction's block time (`> 24h`) or before
///   verification time on 0-conf (`> 2h`) are rejected.
pub(crate) fn validate_tip_temporal_window(
    op_return_bound: bool,
    confirmed: bool,
    block_time: Option<u64>,
    receipt_created_at: u64,
    now_secs: u64,
) -> bool {
    if receipt_created_at > now_secs.saturating_add(MAX_FUTURE_RECEIPT_SKEW_SECS) {
        return false;
    }
    if !op_return_bound {
        if confirmed {
            let Some(bt) = block_time else {
                // Fail closed: without a verified block timestamp, a confirmed non-NBT1 tx
                // cannot be distinguished from an arbitrary historical payment replay.
                return false;
            };
            if receipt_created_at > bt.saturating_add(NON_NBT1_MAX_TX_AGE_SECS) {
                return false;
            }
            if receipt_created_at.saturating_add(NON_NBT1_MAX_BACKDATE_SECS) < bt {
                return false;
            }
        } else if receipt_created_at.saturating_add(ZERO_CONF_MAX_AGE_SECS) < now_secs {
            return false;
        }
    } else if let Some(bt) = block_time {
        if receipt_created_at.saturating_add(NBT1_MAX_BACKDATE_SECS) < bt {
            return false;
        }
    } else if !confirmed
        && receipt_created_at.saturating_add(ZERO_CONF_MAX_AGE_SECS) < now_secs
    {
        return false;
    }
    true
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
    let op_keys = st.verified_by_tx_recipient.get(&key)?;
    if let Some(req_target) = target_event_id {
        op_keys
            .iter()
            .filter_map(|op_k| st.verified.get(op_k))
            .find(|rec| {
                rec.bound_target_event_id
                    .as_deref()
                    .is_some_and(|bound| bound.eq_ignore_ascii_case(req_target))
            })
            .cloned()
    } else {
        op_keys
            .iter()
            .filter_map(|op_k| st.verified.get(op_k))
            .find(|rec| rec.bound_target_event_id.is_none())
            .or_else(|| op_keys.first().and_then(|op_k| st.verified.get(op_k)))
            .cloned()
    }
}

/// Exact-outpoint lookup of a verified BCH tip record for `(txid, vout, recipient_pubkey)`.
pub fn get_verified_bch_tip_for_vout(
    txid: &str,
    vout: u32,
    recipient_pubkey: &str,
    target_event_id: Option<&str>,
) -> Option<VerifiedBchTipRecord> {
    let op_key = outpoint_binding_key(txid, vout, recipient_pubkey);
    let st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let rec = st.verified.get(&op_key)?.clone();
    if let Some(req_target) = target_event_id {
        match rec.bound_target_event_id {
            Some(ref bound) if bound.eq_ignore_ascii_case(req_target) => {}
            _ => return None,
        }
    }
    Some(rec)
}

/// Non-reactive check returning `true` when the on-chain verifier recorded a Double-Spend
/// Proof (DSProof) revocation for `(txid, recipient_pubkey)`.
pub fn is_bch_tip_dsproof_revoked(txid: &str, recipient_pubkey: &str) -> bool {
    let key = cache_key(txid, recipient_pubkey);
    VERIFIER_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .dsproof_revoked
        .contains(&key)
}

/// Reactive Dioxus helper returning `true` if `txid` has a live double-spend proof either
/// in the active BCH wallet's `BCH_WALLET.dsproofs` stream (direct txid or descendant) or
/// in the tip verifier's DSProof revocation cache.
pub fn is_bch_tip_dsproof_flagged_tracked(txid: &str, recipient_pubkey: &str) -> bool {
    let norm_txid = txid.trim();
    if norm_txid.is_empty() {
        return false;
    }
    if dioxus::core::Runtime::try_current().is_some() {
        let _ver = *VERIFIED_BCH_TIPS_VERSION.read();
        let wallet_hit = BCH_WALLET.resolve().dsproofs().read().iter().any(|dsp| {
            dsp.txid.eq_ignore_ascii_case(norm_txid)
                || dsp
                    .descendants
                    .iter()
                    .any(|desc| desc.eq_ignore_ascii_case(norm_txid))
        });
        if wallet_hit {
            return true;
        }
    }
    is_bch_tip_dsproof_revoked(norm_txid, recipient_pubkey)
}

/// Immediately record a tip that THIS client just broadcast on-chain so the sender sees
/// instant optimistic verification on the tipped NoteCard.
///
/// Because this shorthand does not receive the raw on-chain `OP_RETURN` bytes, it does NOT
/// claim `op_return_bound: true`; Fulcrum re-verification upgrades `op_return_bound` once
/// the on-chain `NBT1` commitment is confirmed.
pub fn record_locally_sent_verified_tip(
    txid: &str,
    vout: u32,
    paid_sats: u64,
    recipient_pubkey: &str,
    target_event_id: Option<&str>,
    is_public_sender: bool,
) {
    record_locally_sent_verified_tip_with_op_return(
        txid,
        vout,
        paid_sats,
        recipient_pubkey,
        target_event_id,
        None,
        None,
        is_public_sender,
    );
}

/// Immediately record a locally broadcast tip with its actual on-chain `OP_RETURN` payload (if
/// any), deriving `op_return_bound` strictly via [`evaluate_nbt1_binding`].
#[allow(clippy::too_many_arguments)]
pub fn record_locally_sent_verified_tip_with_op_return(
    txid: &str,
    vout: u32,
    paid_sats: u64,
    recipient_pubkey: &str,
    target_event_id: Option<&str>,
    target_coordinate: Option<&str>,
    on_chain_op_return: Option<Vec<u8>>,
    is_public_sender: bool,
) {
    let norm_txid = txid.trim().to_ascii_lowercase();
    let norm_pk = recipient_pubkey.trim().to_ascii_lowercase();
    let bound_eid = target_event_id.map(|s| s.trim().to_ascii_lowercase());
    let now = crate::platform::timestamp::now_secs();
    let op_return_bound = evaluate_nbt1_binding(
        on_chain_op_return.as_deref(),
        &norm_pk,
        bound_eid.as_deref(),
        target_coordinate,
    )
    .unwrap_or(false);
    let rec = VerifiedBchTipRecord {
        txid: norm_txid.clone(),
        vout,
        paid_sats,
        recipient_pubkey: norm_pk.clone(),
        bound_target_event_id: bound_eid.clone(),
        confirmed: false,
        block_time: None,
        op_return_bound,
        earliest_receipt_ts: now,
        on_chain_op_return,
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
    type SupersededTipUpdate = (Option<String>, Option<String>, Option<(u64, bool)>);
    let now = crate::platform::timestamp::now_secs();
    let mut should_spawn = false;
    let mut superseded_updates: Vec<SupersededTipUpdate> = Vec::new();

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
            let target_norm = parsed
                .target_event_id
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase());
            let req_key = request_key(&key, parsed.vout, target_norm.as_deref());

            let existing_opt = if let Some(vout) = parsed.vout {
                st.verified
                    .get(&outpoint_binding_key(
                        &parsed.txid,
                        vout,
                        &parsed.recipient_pubkey,
                    ))
                    .cloned()
            } else {
                st.verified_by_tx_recipient
                    .get(&key)
                    .and_then(|ops| {
                        ops.iter()
                            .filter_map(|op_k| st.verified.get(op_k))
                            .find(|r| r.bound_target_event_id == target_norm)
                            .or_else(|| ops.first().and_then(|op_k| st.verified.get(op_k)))
                    })
                    .cloned()
            };

            if let Some(existing) = existing_opt {
                // Arbitrate competing receipts locally ONLY when this event provides a valid
                // cryptographic `NBT1` OP_RETURN match superseding an unbound receipt (never
                // allowing untrusted backdated `created_at` timestamps to hijack an outpoint).
                if target_norm != existing.bound_target_event_id
                    && let Some(cand_op_bound) = evaluate_nbt1_binding(
                        existing.on_chain_op_return.as_deref(),
                        &parsed.recipient_pubkey,
                        target_norm.as_deref(),
                        parsed.target_coordinate.as_deref(),
                    )
                    && validate_tip_temporal_window(
                        cand_op_bound,
                        existing.confirmed,
                        existing.block_time,
                        parsed.created_at,
                        now,
                    )
                {
                    let new_wins = cand_op_bound && !existing.op_return_bound;
                    if new_wins {
                        let old_target = existing.bound_target_event_id.clone();
                        let mut updated = existing.clone();
                        updated.bound_target_event_id = target_norm.clone();
                        updated.op_return_bound = cand_op_bound;
                        updated.earliest_receipt_ts = parsed.created_at;
                        let is_me = auth_store::get_pubkey().is_some_and(|me| {
                            me.eq_ignore_ascii_case(&ev.pubkey.to_hex())
                        });
                        insert_verified_record(&mut st, updated.clone());
                        if let Some(ref old_eid) = old_target {
                            remove_credited_outpoint_if_unused(
                                &mut st,
                                old_eid,
                                &updated.txid,
                                updated.vout,
                            );
                        }
                        let should_credit = target_norm.as_ref().is_some_and(|eid| {
                            st.credited_registry_outpoints.insert((
                                eid.clone(),
                                updated.txid.clone(),
                                updated.vout,
                            ))
                        });
                        persist_verified_tips_for_active_account(&st);
                        superseded_updates.push((
                            old_target,
                            target_norm.clone(),
                            should_credit.then_some((updated.paid_sats, is_me)),
                        ));
                    }
                }

                // Re-check unconfirmed 0-conf tips after cooldown to promote to confirmed or catch DSProofs.
                let needs_recheck = !existing.confirmed
                    && now >= existing.last_checked_secs.saturating_add(UNCONFIRMED_RECHECK_SECS);
                if !needs_recheck || st.in_flight.contains(&req_key) {
                    continue;
                }
            }

            // Key in-flight & negative cooldown by `(txid, recipient, vout, target_event_id)` so a
            // spoofed `kind:9323` targeting Note B cannot DoS-block a legitimate NBT1 tip on Note A.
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
                expected_vout: parsed.vout,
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

    for (old_t, new_t, delta) in superseded_updates {
        if let Some(ref old_eid) = old_t
            && let Some(port) = crate::lifecycle::engagement_port()
        {
            port.invalidate_interaction_counts(old_eid);
        }
        bump_verified_version_and_update_registry(new_t.as_deref(), delta);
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
        let req_key = request_key(&key, item.expected_vout, item.target_event_id.as_deref());
        let min_dust_sats = min_dust_floor_for_addresses(&item.recipient_addresses);
        // Verify on-chain payment >= per-address dust floor (NEVER gating on untrusted Nostr `amount` tag!),
        // requiring cryptographic SPV proof verification for confirmed transactions (backed by the local
        // ASERT header chain when synced, falling back cleanly to dual-server SPV while headers catch up).
        let ver_result = verify_bch_payment_with_vout(
            &item.txid,
            &item.recipient_addresses,
            item.expected_vout,
            min_dust_sats,
            None,
            true,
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
        let mut dsproof_flagged = false;
        let mut revoked_targets: Vec<String> = Vec::new();

        {
            let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
            st.in_flight.remove(&req_key);

            match ver_result {
                Ok(ver) if ver.double_spend_detected => {
                    // Fail closed: record DSProof revocation and evict any previously cached
                    // unconfirmed records for `(txid, recipient_pubkey)` so UI badges warn immediately!
                    revoked_targets =
                        apply_dsproof_revocation(&mut st, &item.txid, &item.recipient_pubkey);
                    dsproof_flagged = true;
                    st.failed_until
                        .insert(req_key, now.saturating_add(NEGATIVE_COOLDOWN_SECS));
                }
                Ok(ver) if ver.paid_sats >= min_dust_sats => {
                    if ver.confirmed {
                        st.dsproof_revoked.remove(&key);
                    }
                    let Some((final_bound_target, prev_superseded, should_credit)) =
                        apply_verified_outpoint_resolution(
                            &mut st,
                            &ver.txid,
                            ver.matched_vout,
                            ver.paid_sats,
                            &item.recipient_pubkey,
                            item.target_event_id.clone(),
                            item.target_coordinate.as_deref(),
                            item.receipt_created_at,
                            ver.confirmed,
                            ver.block_time,
                            ver.op_return_data,
                            now,
                        )
                    else {
                        st.failed_until
                            .insert(req_key, now.saturating_add(NEGATIVE_COOLDOWN_SECS));
                        continue;
                    };
                    superseded_prev_target = prev_superseded;
                    if should_credit {
                        let is_me = auth_store::get_pubkey()
                            .is_some_and(|me| me.eq_ignore_ascii_case(&item.sender_pubkey));
                        delta_to_apply = Some((ver.paid_sats, is_me));
                    }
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
        if dsproof_flagged {
            if revoked_targets.is_empty() {
                bump_verified_version_and_update_registry(None, None);
            } else {
                for revoked_eid in revoked_targets {
                    if let Some(port) = crate::lifecycle::engagement_port() {
                        port.invalidate_interaction_counts(&revoked_eid);
                    }
                    bump_verified_version_and_update_registry(Some(&revoked_eid), None);
                }
            }
        }
        if newly_verified {
            bump_verified_version_and_update_registry(
                verified_target_to_invalidate.as_deref(),
                delta_to_apply,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_verified_outpoint_resolution(
    st: &mut VerifierState,
    txid: &str,
    vout: u32,
    paid_sats: u64,
    recipient_pubkey: &str,
    target_event_id: Option<String>,
    target_coordinate: Option<&str>,
    receipt_created_at: u64,
    confirmed: bool,
    block_time: Option<u64>,
    on_chain_op_return: Option<Vec<u8>>,
    now_secs: u64,
) -> Option<(Option<String>, Option<String>, bool)> {
    let norm_txid = txid.trim().to_ascii_lowercase();
    let norm_pk = recipient_pubkey.trim().to_ascii_lowercase();
    let norm_target = target_event_id.map(|s| s.trim().to_ascii_lowercase());

    // Strictly reject mismatched `"NBT1"` OP_RETURN commitments!
    let op_return_bound = evaluate_nbt1_binding(
        on_chain_op_return.as_deref(),
        &norm_pk,
        norm_target.as_deref(),
        target_coordinate,
    )?;

    // Block historical non-NBT1 tx replay and backdated / future-dated receipts.
    if !validate_tip_temporal_window(
        op_return_bound,
        confirmed,
        block_time,
        receipt_created_at,
        now_secs,
    ) {
        return None;
    }

    // Enforce recipient-scoped single-target binding per `(txid, vout, recipient_pubkey)`:
    // cryptographic `NBT1` match supersedes unbound first-seen binding, while competing
    // non-`NBT1` receipts can NEVER hijack an existing binding via backdated `created_at`.
    let op_key = outpoint_binding_key(&norm_txid, vout, &norm_pk);
    let mut final_bound_target = norm_target;
    let mut final_op_bound = op_return_bound;
    let mut final_ts = receipt_created_at;
    let mut superseded_prev_target = None;

    if let Some((prev_target, prev_op, prev_ts)) = st.outpoint_binding.get(&op_key) {
        let new_wins = op_return_bound && !*prev_op;
        if !new_wins {
            final_bound_target = prev_target.clone();
            final_op_bound = *prev_op;
            final_ts = *prev_ts;
        } else if *prev_target != final_bound_target {
            superseded_prev_target = prev_target.clone();
        }
    }

    let rec = VerifiedBchTipRecord {
        txid: norm_txid.clone(),
        vout,
        paid_sats,
        recipient_pubkey: norm_pk,
        bound_target_event_id: final_bound_target.clone(),
        confirmed,
        block_time,
        op_return_bound: final_op_bound,
        earliest_receipt_ts: final_ts,
        on_chain_op_return,
        last_checked_secs: now_secs,
    };
    insert_verified_record(st, rec);
    if let Some(ref old_eid) = superseded_prev_target {
        remove_credited_outpoint_if_unused(st, old_eid, &norm_txid, vout);
    }
    let should_credit = final_bound_target
        .as_ref()
        .is_some_and(|eid| st.credited_registry_outpoints.insert((eid.clone(), norm_txid, vout)));
    Some((final_bound_target, superseded_prev_target, should_credit))
}

fn insert_verified_record(st: &mut VerifierState, rec: VerifiedBchTipRecord) {
    let tx_rec_key = cache_key(&rec.txid, &rec.recipient_pubkey);
    let op_key = outpoint_binding_key(&rec.txid, rec.vout, &rec.recipient_pubkey);
    st.outpoint_binding.insert(
        op_key.clone(),
        (
            rec.bound_target_event_id.clone(),
            rec.op_return_bound,
            rec.earliest_receipt_ts,
        ),
    );
    if !st.verified.contains_key(&op_key) {
        st.verified_order.push_back(op_key.clone());
        let bucket = st.verified_by_tx_recipient.entry(tx_rec_key).or_default();
        if !bucket.contains(&op_key) {
            bucket.push(op_key.clone());
        }
    }
    st.verified.insert(op_key, rec);
    while st.verified_order.len() > MAX_VERIFIED_RECORDS {
        if let Some(oldest) = st.verified_order.pop_front()
            && let Some(evicted) = st.verified.remove(&oldest)
        {
            st.outpoint_binding.remove(&outpoint_binding_key(
                &evicted.txid,
                evicted.vout,
                &evicted.recipient_pubkey,
            ));
            let ev_tx_rec = cache_key(&evicted.txid, &evicted.recipient_pubkey);
            if let Some(bucket) = st.verified_by_tx_recipient.get_mut(&ev_tx_rec) {
                bucket.retain(|k| k != &oldest);
                if bucket.is_empty() {
                    st.verified_by_tx_recipient.remove(&ev_tx_rec);
                }
            }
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
                    block_time: Some(1_700_000_000),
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
        let op_key = outpoint_binding_key(&txid, 0, &recipient);
        st.verified.remove(&op_key);
        st.verified_by_tx_recipient.remove(&cache_key(&txid, &recipient));
        st.verified_order.retain(|k| k != &op_key);
        st.outpoint_binding.remove(&op_key);
    }

    #[test]
    fn historical_non_nbt1_replay_and_backdated_receipts_are_rejected() {
        let now = 1_750_000_000u64;
        // Confirmed non-NBT1 tx from 30 days ago replayed with a fresh receipt -> REJECT.
        let old_block_time = now - 30 * 86_400;
        assert!(!validate_tip_temporal_window(
            false,
            true,
            Some(old_block_time),
            now,
            now
        ));
        // Confirmed non-NBT1 tx from 3 hours ago replayed with a fresh receipt -> REJECT (> 2h).
        assert!(!validate_tip_temporal_window(
            false,
            true,
            Some(now - 10_800),
            now,
            now
        ));
        // Confirmed non-NBT1 tx missing block_time -> fail closed REJECT.
        assert!(!validate_tip_temporal_window(false, true, None, now, now));
        // Legitimate external non-NBT1 tip confirmed 150 minutes after receipt (slow block + +2h
        // BCHN header timestamp drift) -> ACCEPT (within 8h NON_NBT1_MAX_BACKDATE_SECS).
        assert!(validate_tip_temporal_window(
            false,
            true,
            Some(now - 300),
            now - 9_300,
            now
        ));
        // Non-NBT1 receipt backdated > 8h before block_time -> REJECT.
        assert!(!validate_tip_temporal_window(
            false,
            true,
            Some(now - 300),
            now - 30_000,
            now
        ));
        // Non-NBT1 0-conf receipt backdated > 2h before now -> REJECT.
        assert!(!validate_tip_temporal_window(
            false,
            false,
            None,
            now - 10_000,
            now
        ));
        // Future-dated receipt (> 10 min ahead of now) -> REJECT even for NBT1.
        assert!(!validate_tip_temporal_window(
            true,
            true,
            Some(now),
            now + 3_600,
            now
        ));
        // Fresh non-NBT1 confirmed tip within 2h window -> ACCEPT.
        assert!(validate_tip_temporal_window(
            false,
            true,
            Some(now - 600),
            now - 300,
            now
        ));
        // Historical confirmed NBT1 tip (cryptographically bound) -> ACCEPT.
        assert!(validate_tip_temporal_window(
            true,
            true,
            Some(old_block_time),
            old_block_time + 120,
            now
        ));
    }

    #[test]
    fn backdated_created_at_cannot_hijack_and_cross_recipient_outpoints_are_isolated() {
        let mut st = VerifierState::default();
        let txid = "ab".repeat(32);
        let alice = "11".repeat(32);
        let bob = "22".repeat(32);
        let note_a = "aa".repeat(32);
        let note_b = "bb".repeat(32);
        let note_c = "cc".repeat(32);
        let now = 1_750_000_000u64;
        let bt = now - 600;

        // 1. Alice's non-NBT1 tip on note_a is verified first.
        let res_a = apply_verified_outpoint_resolution(
            &mut st,
            &txid,
            0,
            10_000,
            &alice,
            Some(note_a.clone()),
            None,
            bt + 60,
            true,
            Some(bt),
            None,
            now,
        )
        .expect("initial Alice tip accepted");
        assert_eq!(res_a.0.as_deref(), Some(note_a.as_str()));
        assert!(res_a.2);

        // 2. Attacker submits a competing non-NBT1 receipt for Alice targeting note_b with an
        //    EARLIER backdated created_at (`bt - 100`) -> MUST NOT hijack note_a!
        let res_hijack = apply_verified_outpoint_resolution(
            &mut st,
            &txid,
            0,
            10_000,
            &alice,
            Some(note_b.clone()),
            None,
            bt - 100,
            true,
            Some(bt),
            None,
            now,
        )
        .expect("resolution stays pinned to existing target");
        assert_eq!(
            res_hijack.0.as_deref(),
            Some(note_a.as_str()),
            "backdated created_at must never hijack an already-bound outpoint"
        );
        assert!(res_hijack.1.is_none());

        // 3. Cross-recipient isolation: Bob verifying `(txid, 0)` on note_c MUST NOT collide
        //    with or overwrite Alice's binding to note_a!
        let res_bob = apply_verified_outpoint_resolution(
            &mut st,
            &txid,
            0,
            10_000,
            &bob,
            Some(note_c.clone()),
            None,
            bt + 30,
            true,
            Some(bt),
            None,
            now,
        )
        .expect("Bob verification isolated under Bob's pubkey");
        assert_eq!(res_bob.0.as_deref(), Some(note_c.as_str()));
        assert_eq!(
            st.verified
                .get(&outpoint_binding_key(&txid, 0, &alice))
                .and_then(|r| r.bound_target_event_id.as_deref()),
            Some(note_a.as_str()),
            "Bob's verification must never alter Alice's bound target"
        );

        // 4. Cryptographic NBT1 OP_RETURN match CAN supersede an unbound record for Alice.
        let nbt1_b = compute_bch_tip_op_return(&alice, Some(&note_b), None).unwrap();
        let res_nbt1 = apply_verified_outpoint_resolution(
            &mut st,
            &txid,
            0,
            10_000,
            &alice,
            Some(note_b.clone()),
            None,
            bt + 120,
            true,
            Some(bt),
            Some(nbt1_b.to_vec()),
            now,
        )
        .expect("NBT1 match supersedes non-NBT1");
        assert_eq!(res_nbt1.0.as_deref(), Some(note_b.as_str()));
        assert_eq!(res_nbt1.1.as_deref(), Some(note_a.as_str()));
        assert!(
            st.verified
                .get(&outpoint_binding_key(&txid, 0, &alice))
                .unwrap()
                .op_return_bound
        );
    }

    #[test]
    fn locally_sent_tip_derives_op_return_bound_instead_of_hardcoding_true() {
        let txid_unbound = "d1".repeat(32);
        let txid_bound = "d2".repeat(32);
        let recipient = "33".repeat(32);
        let note_a = "44".repeat(32);

        // Without OP_RETURN payload, op_return_bound MUST be false (never hardcoded true).
        record_locally_sent_verified_tip(
            &txid_unbound,
            0,
            2_000,
            &recipient,
            Some(&note_a),
            true,
        );
        let rec_unbound = get_verified_bch_tip(&txid_unbound, &recipient, Some(&note_a))
            .expect("unbound local record stored");
        assert!(!rec_unbound.op_return_bound);

        // With matching NBT1 OP_RETURN payload, op_return_bound MUST be true.
        let nbt1 = compute_bch_tip_op_return(&recipient, Some(&note_a), None).unwrap();
        record_locally_sent_verified_tip_with_op_return(
            &txid_bound,
            0,
            2_000,
            &recipient,
            Some(&note_a),
            None,
            Some(nbt1.to_vec()),
            true,
        );
        let rec_bound = get_verified_bch_tip(&txid_bound, &recipient, Some(&note_a))
            .expect("bound local record stored");
        assert!(rec_bound.op_return_bound);

        // Clean up static state for other tests.
        let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
        for t in [&txid_unbound, &txid_bound] {
            let op_key = outpoint_binding_key(t, 0, &recipient);
            st.verified.remove(&op_key);
            st.verified_by_tx_recipient.remove(&cache_key(t, &recipient));
            st.verified_order.retain(|k| k != &op_key);
            st.outpoint_binding.remove(&op_key);
            st.credited_registry_outpoints
                .remove(&(note_a.clone(), t.clone(), 0));
        }
    }

    #[test]
    fn min_dust_floor_for_addresses_respects_p2sh20_p2pkh_and_p2sh32() {
        use nostrblue_protocol::bch_tips::{
            encode_cashaddr_p2pkh, encode_cashaddr_raw, CashAddrNetwork, CashAddrType,
        };
        let p2pkh = encode_cashaddr_p2pkh(CashAddrNetwork::Mainnet, &[0u8; 20]);
        let p2sh20 = encode_cashaddr_raw(
            CashAddrNetwork::Mainnet,
            CashAddrType::P2sh20,
            false,
            &[0x11u8; 20],
        )
        .unwrap();
        let p2sh32 = encode_cashaddr_raw(
            CashAddrNetwork::Mainnet,
            CashAddrType::P2sh32,
            false,
            &[0x22u8; 32],
        )
        .unwrap();

        assert_eq!(min_dust_floor_for_addresses(std::slice::from_ref(&p2pkh)), 546);
        assert_eq!(min_dust_floor_for_addresses(std::slice::from_ref(&p2sh20)), 540);
        assert_eq!(min_dust_floor_for_addresses(std::slice::from_ref(&p2sh32)), 576);
        assert_eq!(min_dust_floor_for_addresses(&[p2pkh, p2sh20, p2sh32]), 540);
        assert_eq!(min_dust_floor_for_addresses(&[]), BCH_DUST_FLOOR_SATS);
    }

    #[test]
    fn dsproof_revocation_evicts_verified_tips_and_flags_live_lookup() {
        let txid = "f9".repeat(32);
        let recipient = "a8".repeat(32);
        let note_a = "b7".repeat(32);

        record_locally_sent_verified_tip(&txid, 0, 5_000, &recipient, Some(&note_a), false);
        assert!(get_verified_bch_tip(&txid, &recipient, Some(&note_a)).is_some());
        assert!(!is_bch_tip_dsproof_revoked(&txid, &recipient));
        assert!(!is_bch_tip_dsproof_flagged_tracked(&txid, &recipient));

        let revoked = {
            let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
            apply_dsproof_revocation(&mut st, &txid, &recipient)
        };
        assert_eq!(revoked, vec![note_a.clone()]);
        assert!(get_verified_bch_tip(&txid, &recipient, Some(&note_a)).is_none());
        assert!(is_bch_tip_dsproof_revoked(&txid, &recipient));
        assert!(is_bch_tip_dsproof_flagged_tracked(&txid, &recipient));

        // Clean up static state for other tests.
        let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let key = cache_key(&txid, &recipient);
        st.dsproof_revoked.remove(&key);
        st.dsproof_revoked_order.retain(|k| k != &key);
    }

    #[test]
    fn multi_vout_outputs_to_same_recipient_do_not_collide() {
        let txid = "e5".repeat(32);
        let recipient = "55".repeat(32);
        let note_a = "66".repeat(32);
        let note_b = "77".repeat(32);

        record_locally_sent_verified_tip(&txid, 0, 3_000, &recipient, Some(&note_a), false);
        record_locally_sent_verified_tip(&txid, 1, 7_000, &recipient, Some(&note_b), false);

        let rec_a = get_verified_bch_tip(&txid, &recipient, Some(&note_a))
            .expect("vout 0 bound to note_a");
        let rec_b = get_verified_bch_tip(&txid, &recipient, Some(&note_b))
            .expect("vout 1 bound to note_b");
        assert_eq!(rec_a.vout, 0);
        assert_eq!(rec_a.paid_sats, 3_000);
        assert_eq!(rec_b.vout, 1);
        assert_eq!(rec_b.paid_sats, 7_000);

        // Exact-vout lookup pins the specific output strictly.
        assert_eq!(
            get_verified_bch_tip_for_vout(&txid, 0, &recipient, Some(&note_a))
                .map(|r| r.paid_sats),
            Some(3_000)
        );
        assert!(get_verified_bch_tip_for_vout(&txid, 0, &recipient, Some(&note_b)).is_none());
        assert_eq!(
            get_verified_bch_tip_for_vout(&txid, 1, &recipient, Some(&note_b))
                .map(|r| r.paid_sats),
            Some(7_000)
        );

        // Clean up static state for other tests.
        let mut st = VERIFIER_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let _ = apply_dsproof_revocation(&mut st, &txid, &recipient);
        let key = cache_key(&txid, &recipient);
        st.dsproof_revoked.remove(&key);
        st.dsproof_revoked_order.retain(|k| k != &key);
    }
}
