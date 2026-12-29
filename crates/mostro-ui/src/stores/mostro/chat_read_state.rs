//! D5: per-(order, channel) chat unread-count tracking.
//!
//! Stores `last_read_at` timestamps in `platform::storage` so the user
//! can dismiss the chat panel and pick up where they left off across
//! app restarts. Used by the sidebar (Mostro entry badge) and the
//! trade list (per-row badge).
//!
//! Channels:
//! - "peer" — P2P trade chat between counterparties.
//! - "dispute" — dispute chat with the assigned solver.
//!
//! Mirrors Mobile's `chat_read_status_service.dart` /
//! `dispute_read_status_service.dart` patterns.

use crate::platform::storage;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use dioxus::prelude::*;

const KEY_PREFIX: &str = "mostro/chat_read_state/";
const READ_INDEX_PREFIX: &str = "mostro/chat_read_state_index";
const CHAT_UNREAD_CAP: usize = 512;

pub const PEER: &str = "peer";
pub const DISPUTE: &str = "dispute";

/// Reactive version counter bumped whenever chat messages are saved or a chat
/// channel's read watermark advances.
pub static CHAT_UNREAD_VERSION: GlobalSignal<u64> = Signal::global(|| 0);

/// O(1) per-conversation unread counter keyed by `"{channel}/{id}"`.
/// Eliminates render-time storage reads & NIP-44 decryptions in Sidebar,
/// My Trades, Trade Detail tabs, and Notifications.
pub static CHAT_UNREAD_BY_HISTORY: GlobalEntityStore<String, usize> =
    Global::new(|| EntityMap::new(CHAT_UNREAD_CAP));

/// O(1) total unread Mostro chat count across all monitored conversations.
pub static CHAT_TOTAL_UNREAD: GlobalSignal<usize> = Signal::global(|| 0);

pub fn history_unread_key(channel: &str, id: &str) -> String {
    format!("{channel}/{id}")
}

pub fn bump_unread_version() {
    if dioxus::core::Runtime::try_current().is_some() {
        let next = CHAT_UNREAD_VERSION.peek().wrapping_add(1);
        *CHAT_UNREAD_VERSION.write() = next;
    }
}

/// Pure in-memory reset of all chat unread signals (called on logout & Vault lock).
pub fn clear_memory() {
    if dioxus::core::Runtime::try_current().is_some() {
        CHAT_UNREAD_BY_HISTORY.resolve().clear_entries();
        *CHAT_TOTAL_UNREAD.write() = 0;
        *CHAT_UNREAD_VERSION.write() = 0;
    }
}

fn recompute_total_from_map() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let total: usize = CHAT_UNREAD_BY_HISTORY
        .resolve()
        .snapshot_entries()
        .into_values()
        .sum();
    if *CHAT_TOTAL_UNREAD.peek() != total {
        *CHAT_TOTAL_UNREAD.write() = total;
    }
}

/// One-time hydration of [`CHAT_UNREAD_BY_HISTORY`] and [`CHAT_TOTAL_UNREAD`]
/// from encrypted local chat logs at login/startup so all subsequent UI reads
/// are strictly O(1).
pub fn hydrate_unread_counts() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = CHAT_UNREAD_BY_HISTORY.resolve();
    store.clear_entries();
    let trades = crate::stores::mostro::trade_store::all_trades();
    let mut total = 0usize;
    for trade in &trades {
        let msgs = super::chat_log::load_chat_messages(&trade.order_id);
        let peer_last = get_last_read_at(&trade.order_id, PEER).unwrap_or(0);
        let peer_unread = msgs
            .iter()
            .filter(|m| !m.is_me && m.timestamp > peer_last)
            .count();
        if peer_unread > 0 {
            store.insert_entry(history_unread_key(PEER, &trade.order_id), peer_unread);
            total = total.saturating_add(peer_unread);
        }
        let fallback_did = format!("order-{}", trade.order_id);
        let dispute_ids: Vec<&str> = match trade.dispute_id.as_deref() {
            Some(did) if !did.is_empty() && did != fallback_did => {
                vec![did, fallback_did.as_str()]
            }
            Some(did) if !did.is_empty() => vec![did],
            _ => vec![fallback_did.as_str()],
        };
        for did in dispute_ids {
            let dmsgs: Vec<super::chat_log::ChatMsg> =
                super::chat_log::load_dispute_chat_messages(did)
                    .into_iter()
                    .map(super::chat_log::DisputeChatMsg::into_chat_msg)
                    .collect();
            let disp_last = get_last_read_at(did, DISPUTE).unwrap_or(0);
            let disp_unread = dmsgs
                .iter()
                .filter(|m| !m.is_me && m.timestamp > disp_last)
                .count();
            if disp_unread > 0 {
                store.insert_entry(history_unread_key(DISPUTE, did), disp_unread);
                total = total.saturating_add(disp_unread);
            }
        }
    }
    *CHAT_TOTAL_UNREAD.write() = total;
}

/// Increment the O(1) unread counter for `(order_id, channel)` when a new
/// incoming message arrives while the user is not viewing that conversation.
pub fn record_incoming_unread(order_id: &str, channel: &str) {
    if order_id.is_empty() || dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let key = history_unread_key(channel, order_id);
    let store = CHAT_UNREAD_BY_HISTORY.resolve();
    let next = store.peek_entry(&key).unwrap_or(0).saturating_add(1);
    store.insert_entry(key, next);
    let total = CHAT_TOTAL_UNREAD.peek().saturating_add(1);
    *CHAT_TOTAL_UNREAD.write() = total;
    bump_unread_version();
}

fn active_account_scope() -> Option<String> {
    dioxus::core::Runtime::try_current()?;
    crate::stores::auth_store::get_pubkey()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

fn normalized_scope(account_pubkey: Option<&str>) -> Option<String> {
    account_pubkey
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .or_else(active_account_scope)
}

fn read_index_key_for(account_pubkey: Option<&str>) -> String {
    match normalized_scope(account_pubkey) {
        Some(acct) => format!("{READ_INDEX_PREFIX}/{acct}"),
        None => READ_INDEX_PREFIX.to_string(),
    }
}

fn read_index_key() -> String {
    read_index_key_for(None)
}

fn record_read_key(key: &str) {
    let idx_key = read_index_key();
    let mut keys: Vec<String> = storage::get::<String>(&idx_key)
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    if !keys.iter().any(|k| k == key) {
        keys.push(key.to_string());
        if let Ok(json) = serde_json::to_string(&keys) {
            let _ = storage::set(&idx_key, &json);
        }
    }
}

fn legacy_storage_key(order_id: &str, channel: &str) -> String {
    format!("{KEY_PREFIX}{channel}/{order_id}")
}

fn storage_key_for(account_pubkey: Option<&str>, order_id: &str, channel: &str) -> String {
    match normalized_scope(account_pubkey) {
        Some(acct) => format!("{KEY_PREFIX}{acct}/{channel}/{order_id}"),
        None => legacy_storage_key(order_id, channel),
    }
}

fn storage_key(order_id: &str, channel: &str) -> String {
    storage_key_for(None, order_id, channel)
}

/// Get the unix-secs timestamp of the last time the user opened the chat
/// panel for this `(order_id, channel)`. `None` means "never opened".
pub fn get_last_read_at(order_id: &str, channel: &str) -> Option<i64> {
    let scoped = storage_key(order_id, channel);
    if let Ok(ts) = storage::get::<i64>(&scoped) {
        return Some(ts);
    }
    let legacy = legacy_storage_key(order_id, channel);
    if legacy != scoped {
        return storage::get::<i64>(&legacy).ok();
    }
    None
}

/// Mark `(order_id, channel)` as read up to `newest_msg_ts` (or `now`).
///
/// Only persists and bumps [`CHAT_UNREAD_VERSION`] when unread count dropped or
/// `newest_msg_ts > prev_last_read`, preventing redundant `use_effect` loops in
/// `use_mostro_chat_channel`.
pub fn mark_read_up_to(order_id: &str, channel: &str, newest_msg_ts: Option<i64>) {
    if order_id.is_empty() {
        return;
    }
    let prev_last_read = get_last_read_at(order_id, channel).unwrap_or(0);
    let mut cleared_unread = false;
    if dioxus::core::Runtime::try_current().is_some() {
        let key = history_unread_key(channel, order_id);
        let store = CHAT_UNREAD_BY_HISTORY.resolve();
        if store.peek_entry(&key).unwrap_or(0) > 0 {
            store.remove_entry(&key);
            recompute_total_from_map();
            cleared_unread = true;
        }
    }
    let now = crate::platform::timestamp::now_secs() as i64;
    let target_ts = newest_msg_ts.map_or(now, |ts| ts.max(now));
    let needs_watermark_bump = cleared_unread
        || prev_last_read == 0
        || newest_msg_ts.is_some_and(|ts| ts > prev_last_read);
    if !needs_watermark_bump {
        return;
    }
    let key = storage_key(order_id, channel);
    let _ = storage::set(&key, &target_ts);
    record_read_key(&key);
    if cleared_unread {
        bump_unread_version();
    }
}

/// Mark `(order_id, channel)` as read at the current timestamp.
#[allow(dead_code)]
pub fn mark_read(order_id: &str, channel: &str) {
    mark_read_up_to(order_id, channel, None);
}

/// O(1) reactive unread count for a single `(order_id, channel)` — zero storage
/// reads and zero NIP-44 decryptions during render.
pub fn unread_count_for(order_id: &str, channel: &str) -> usize {
    if order_id.is_empty() || dioxus::core::Runtime::try_current().is_none() {
        return 0;
    }
    let key = history_unread_key(channel, order_id);
    CHAT_UNREAD_BY_HISTORY
        .resolve()
        .get_tracked(&key)
        .unwrap_or(0)
}

/// O(1) reactive total unread chat messages for a trade across peer chat,
/// real `dispute_id` solver chat, AND early `order-{order_id}` fallback solver chat (`M8`).
pub fn unread_count_for_trade(order_id: &str, dispute_id: Option<&str>) -> usize {
    let peer = unread_count_for(order_id, PEER);
    let fallback_id = format!("order-{order_id}");
    let fallback_disp = unread_count_for(&fallback_id, DISPUTE);
    let real_disp = dispute_id
        .filter(|did| !did.is_empty() && *did != fallback_id)
        .map(|did| unread_count_for(did, DISPUTE))
        .unwrap_or(0);
    peer.saturating_add(fallback_disp).saturating_add(real_disp)
}

/// Migrate read watermark and in-memory unread counter from `dispute/order-{order_id}`
/// to `dispute/{dispute_id}` once the real `dispute_id` arrives (`M8`).
pub fn migrate_dispute_fallback_unread(order_id: &str, dispute_id: &str) {
    if order_id.is_empty() || dispute_id.is_empty() {
        return;
    }
    let fallback_id = format!("order-{order_id}");
    if fallback_id == dispute_id {
        return;
    }
    if let Some(fb_ts) = get_last_read_at(&fallback_id, DISPUTE) {
        let cur_ts = get_last_read_at(dispute_id, DISPUTE).unwrap_or(0);
        let merged_ts = fb_ts.max(cur_ts);
        let target_key = storage_key(dispute_id, DISPUTE);
        let _ = storage::set(&target_key, &merged_ts);
        record_read_key(&target_key);
        let _ = storage::delete(&storage_key(&fallback_id, DISPUTE));
        let _ = storage::delete(&legacy_storage_key(&fallback_id, DISPUTE));
    }
    if dioxus::core::Runtime::try_current().is_some() {
        let fb_key = history_unread_key(DISPUTE, &fallback_id);
        let target_key = history_unread_key(DISPUTE, dispute_id);
        let store = CHAT_UNREAD_BY_HISTORY.resolve();
        let fb_count = store.peek_entry(&fb_key).unwrap_or(0);
        if fb_count > 0 {
            store.remove_entry(&fb_key);
            let merged = store.peek_entry(&target_key).unwrap_or(0).saturating_add(fb_count);
            store.insert_entry(target_key, merged);
            recompute_total_from_map();
            bump_unread_version();
        }
    }
}

/// Purge persisted read watermarks and in-memory unread counters for a deleted
/// or pruned trade (`M17`).
pub fn clear_for_trade(order_id: &str, dispute_id: Option<&str>) {
    let mut keys_to_drop: Vec<String> = Vec::new();
    if !order_id.is_empty() {
        let _ = storage::delete(&storage_key(order_id, PEER));
        let _ = storage::delete(&legacy_storage_key(order_id, PEER));
        keys_to_drop.push(history_unread_key(PEER, order_id));
        let fallback_id = format!("order-{order_id}");
        let _ = storage::delete(&storage_key(&fallback_id, DISPUTE));
        let _ = storage::delete(&legacy_storage_key(&fallback_id, DISPUTE));
        keys_to_drop.push(history_unread_key(DISPUTE, &fallback_id));
    }
    if let Some(did) = dispute_id.filter(|d| !d.is_empty()) {
        let _ = storage::delete(&storage_key(did, DISPUTE));
        let _ = storage::delete(&legacy_storage_key(did, DISPUTE));
        keys_to_drop.push(history_unread_key(DISPUTE, did));
    }
    if dioxus::core::Runtime::try_current().is_some() {
        let store = CHAT_UNREAD_BY_HISTORY.resolve();
        let mut changed = false;
        for key in keys_to_drop {
            if store.peek_entry(&key).is_some() {
                store.remove_entry(&key);
                changed = true;
            }
        }
        if changed {
            recompute_total_from_map();
            bump_unread_version();
        }
    }
}

/// O(1) total unread count across all monitored Mostro trade & dispute chats.
pub fn total_unread_count() -> usize {
    if dioxus::core::Runtime::try_current().is_none() {
        return 0;
    }
    *CHAT_TOTAL_UNREAD.read()
}

/// Wipe all read state for `account_pubkey` (or active account). Used on logout
/// BEFORE `trade_store::clear_all_for_account()`.
pub fn reset_all_for_account(account_pubkey: Option<&str>) {
    let idx_key = read_index_key_for(account_pubkey);
    if let Ok(json) = storage::get::<String>(&idx_key)
        && let Ok(keys) = serde_json::from_str::<Vec<String>>(&json)
    {
        for key in keys {
            let _ = storage::delete(&key);
        }
    }
    let _ = storage::delete(&idx_key);
    let _ = storage::delete(READ_INDEX_PREFIX);

    if dioxus::core::Runtime::try_current().is_some() {
        let trades = crate::stores::mostro::trade_store::TRADES.peek().clone();
        for trade in &trades {
            let _ = storage::delete(&storage_key_for(account_pubkey, &trade.order_id, PEER));
            let _ = storage::delete(&legacy_storage_key(&trade.order_id, PEER));
            let fallback_id = format!("order-{}", trade.order_id);
            let _ = storage::delete(&storage_key_for(account_pubkey, &fallback_id, DISPUTE));
            let _ = storage::delete(&legacy_storage_key(&fallback_id, DISPUTE));
            if let Some(ref did) = trade.dispute_id {
                let _ = storage::delete(&storage_key_for(account_pubkey, did, DISPUTE));
                let _ = storage::delete(&legacy_storage_key(did, DISPUTE));
            }
        }
        clear_memory();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::chat_log::ChatMsg;

    fn msg(timestamp: i64, is_me: bool) -> ChatMsg {
        ChatMsg {
            content: "test".to_string(),
            sender_hex: "deadbeef".to_string(),
            is_me,
            timestamp,
            attachments: vec![],
        }
    }

    /// Pure count helper (doesn't touch storage). Tests the filtering
    /// logic without needing platform::storage.
    fn count_unread_since(
        last_read_at: i64,
        messages: &[ChatMsg],
    ) -> usize {
        messages.iter().filter(|m| !m.is_me && m.timestamp > last_read_at).count()
    }

    #[test]
    fn count_unread_excludes_is_me_messages() {
        let msgs = vec![
            msg(100, false),
            msg(200, true), // sent by me — don't count
            msg(300, false),
        ];
        assert_eq!(count_unread_since(0, &msgs), 2);
    }

    #[test]
    fn count_unread_respects_last_read_at() {
        let msgs = vec![
            msg(100, false), // before last_read — read
            msg(200, false), // after — unread
            msg(300, false), // after — unread
        ];
        assert_eq!(count_unread_since(150, &msgs), 2);
    }

    #[test]
    fn count_unread_handles_never_read() {
        let msgs = vec![
            msg(100, false),
            msg(200, false),
        ];
        // last_read_at = 0 means "never read" — all incoming messages unread.
        assert_eq!(count_unread_since(0, &msgs), 2);
    }

    #[test]
    fn count_unread_empty_messages() {
        let msgs: Vec<ChatMsg> = vec![];
        assert_eq!(count_unread_since(0, &msgs), 0);
    }

    #[test]
    fn storage_key_format() {
        assert_eq!(
            storage_key("order-123", PEER),
            "mostro/chat_read_state/peer/order-123"
        );
        assert_eq!(
            storage_key("dispute-456", DISPUTE),
            "mostro/chat_read_state/dispute/dispute-456"
        );
    }

    #[test]
    fn o1_unread_store_increments_and_clears_without_storage_decrypt() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt = dioxus::core::RuntimeGuard::new(vdom.runtime());
        clear_memory();
        assert_eq!(total_unread_count(), 0);
        assert_eq!(unread_count_for("ord-1", PEER), 0);

        record_incoming_unread("ord-1", PEER);
        record_incoming_unread("ord-1", PEER);
        record_incoming_unread("disp-1", DISPUTE);
        assert_eq!(unread_count_for("ord-1", PEER), 2);
        assert_eq!(unread_count_for("disp-1", DISPUTE), 1);
        assert_eq!(total_unread_count(), 3);

        clear_memory();
        assert_eq!(total_unread_count(), 0);
        assert_eq!(unread_count_for("ord-1", PEER), 0);
    }
}
