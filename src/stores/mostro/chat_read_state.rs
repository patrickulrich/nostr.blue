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
use dioxus::prelude::*;

const KEY_PREFIX: &str = "mostro/chat_read_state/";
const READ_INDEX_PREFIX: &str = "mostro/chat_read_state_index";

pub const PEER: &str = "peer";
pub const DISPUTE: &str = "dispute";

/// Reactive version counter bumped whenever chat messages are saved or a chat
/// channel is marked read, so sidebar and trade-row unread badges update live.
pub static CHAT_UNREAD_VERSION: GlobalSignal<u64> = Signal::global(|| 0);

pub fn bump_unread_version() {
    let next = CHAT_UNREAD_VERSION.peek().wrapping_add(1);
    *CHAT_UNREAD_VERSION.write() = next;
}

pub fn clear_unread_version() {
    *CHAT_UNREAD_VERSION.write() = 0;
}

fn active_account_scope() -> Option<String> {
    dioxus_core::Runtime::try_current()?;
    crate::stores::auth_store::get_pubkey()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

fn read_index_key() -> String {
    match active_account_scope() {
        Some(acct) => format!("{READ_INDEX_PREFIX}/{acct}"),
        None => READ_INDEX_PREFIX.to_string(),
    }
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

fn storage_key(order_id: &str, channel: &str) -> String {
    match active_account_scope() {
        Some(acct) => format!("{KEY_PREFIX}{acct}/{channel}/{order_id}"),
        None => legacy_storage_key(order_id, channel),
    }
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

/// Mark `(order_id, channel)` as read at the current timestamp and notify
/// reactive unread-count subscribers.
pub fn mark_read(order_id: &str, channel: &str) {
    if order_id.is_empty() {
        return;
    }
    let now = crate::platform::timestamp::now_secs() as i64;
    let key = storage_key(order_id, channel);
    let _ = storage::set(&key, &now);
    record_read_key(&key);
    bump_unread_version();
}

/// Count unread messages: messages in `messages` whose `timestamp` is
/// strictly greater than `last_read_at` (or all messages if never read).
/// Excludes messages sent by the local user (`is_me == true`).
pub fn unread_count(
    order_id: &str,
    channel: &str,
    messages: &[super::chat_log::ChatMsg],
) -> usize {
    let _ = *CHAT_UNREAD_VERSION.read();
    let last_read_at = get_last_read_at(order_id, channel).unwrap_or(0);
    messages
        .iter()
        .filter(|m| !m.is_me && m.timestamp > last_read_at)
        .count()
}

/// Total unread count across all known trade + dispute chats.
///
/// Subscribes to `CHAT_UNREAD_VERSION` and `TRADES` so sidebar and badge UIs
/// re-render automatically when messages arrive or chats are opened.
pub fn total_unread_count() -> usize {
    let _ = *CHAT_UNREAD_VERSION.read();
    let trades = crate::stores::mostro::trade_store::all_trades_for_daemon();
    let mut total = 0usize;
    for trade in &trades {
        let msgs = super::chat_log::load_chat_messages(&trade.order_id);
        total += unread_count(&trade.order_id, PEER, &msgs);
        if let Some(ref did) = trade.dispute_id {
            let dmsgs: Vec<super::chat_log::ChatMsg> =
                super::chat_log::load_dispute_chat_messages(did)
                    .into_iter()
                    .map(super::chat_log::DisputeChatMsg::into_chat_msg)
                    .collect();
            total += unread_count(did, DISPUTE, &dmsgs);
        }
    }
    total
}

/// Wipe all read state. Used on logout BEFORE `trade_store::clear_all()`.
pub fn reset_all() {
    let idx_key = read_index_key();
    if let Ok(json) = storage::get::<String>(&idx_key)
        && let Ok(keys) = serde_json::from_str::<Vec<String>>(&json)
    {
        for key in keys {
            let _ = storage::delete(&key);
        }
    }
    let _ = storage::delete(&idx_key);
    let _ = storage::delete(READ_INDEX_PREFIX);

    let trades = crate::stores::mostro::trade_store::TRADES.read().clone();
    for trade in &trades {
        let _ = storage::delete(&storage_key(&trade.order_id, PEER));
        let _ = storage::delete(&legacy_storage_key(&trade.order_id, PEER));
        if let Some(ref did) = trade.dispute_id {
            let _ = storage::delete(&storage_key(did, DISPUTE));
            let _ = storage::delete(&legacy_storage_key(did, DISPUTE));
        }
    }
    clear_unread_version();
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
}
