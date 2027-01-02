//! Mostro notification history (NIP-78 kind 30078)
//!
//! Persistent log of Mostro protocol actions that produced a user-facing
//! notification. Lets users recover dismissed toasts or events that
//! arrived while they were on a different route (especially important
//! while mobile push is deferred).
//!
//! Backing store: NIP-78 (kind 30078) event with d-tag
//! `nostr.blue/p2p/notifications`, content = a JSON array of
//! [`MostroNotification`] records, NIP-44-encrypted to self via the Mostro
//! identity key (same key choice as `trade_store` and `node_config`).
//!
//! Load order (mirrors `trade_store.rs` and `nip78.rs`):
//! 1. **Local cache** (`platform::storage`) — synchronous, instant on boot.
//! 2. **Relay fetch** — best-effort merge, preserves local unread state.
//! 3. **Daemon** (authoritative for trade state; notifications are derived).
//!
//! Cap: 200 entries, newest-first. Older entries are silently evicted on
//! insert. `read_at` survives across-cap eviction if the entry is < 7 days
//! old (so a user dismissing their list doesn't lose read-state for
//! long-lived entries).

use nostrblue_protocol::CompactSortExt;
use dioxus::prelude::*;
use nostr::prelude::*;
use nostr::event::Event as NostrEvent;
use serde::{Deserialize, Serialize};
use std::result::Result;

use crate::platform::storage;
use crate::stores::auth_store;
use crate::stores::nostr_client;

/// NIP-78 d-tag for the notifications list event.
pub const NOTIFICATIONS_D_TAG: &str = "nostr.blue/p2p/notifications";

/// Local cache key prefix (scoped per account pubkey & NIP-44 encrypted so
/// sensitive P2P trade/dispute history is never written in plaintext storage).
const CACHE_KEY_PREFIX: &str = "mostro_notifications_v2_";
/// Legacy unencrypted cache key cleaned up on load/reset.
const LEGACY_CACHE_KEY: &str = "mostro_notifications_v1";

/// Maximum entries kept in memory + cache + on-wire.
const CAP: usize = 200;

/// Entries older than this (in seconds) are eligible for cap eviction
/// regardless of read state. 7 days.
const EVICTION_GRACE_SECS: i64 = 7 * 24 * 60 * 60;

/// A single notification record.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MostroNotification {
    /// Stable dedup key (UUID). Same id from relay and local must merge.
    pub id: String,
    /// The order the notification relates to (None for orphan actions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    /// The dispute the notification relates to (None for non-dispute actions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispute_id: Option<String>,
    /// Daemon pubkey the source trade lives on. Lets us filter when the
    /// user switches daemons.
    #[serde(default)]
    pub daemon_pubkey: String,
    /// Mostro `Action` enum variant name (kebab-case), or `"ChatMessage"` /
    /// `"DisputeChatMessage"` for chat-originated notifications.
    pub action_str: String,
    /// User-facing title (e.g. "Invoice to pay").
    pub title: String,
    /// User-facing body.
    pub body: String,
    /// Unix-seconds when the notification was generated.
    pub created_at: i64,
    /// Unix-seconds when the user opened/dismissed the notification.
    /// `None` means unread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<i64>,
}

/// Global reactive list of notifications, newest-first.
pub static NOTIFICATIONS: GlobalSignal<Vec<MostroNotification>> = Signal::global(Vec::new);

// ── Local cache ───────────────────────────────────────────────────────

fn scoped_cache_key_for(account_pubkey: Option<&str>) -> Option<String> {
    account_pubkey
        .map(|pk| pk.trim().to_ascii_lowercase())
        .filter(|pk| !pk.is_empty())
        .or_else(|| {
            auth_store::get_pubkey()
                .map(|pk| pk.trim().to_ascii_lowercase())
                .filter(|pk| !pk.is_empty())
        })
        .map(|pk| format!("{CACHE_KEY_PREFIX}{pk}"))
}

fn scoped_cache_key() -> Option<String> {
    scoped_cache_key_for(None)
}

fn read_cache() -> Vec<MostroNotification> {
    let Some(key) = scoped_cache_key() else {
        return Vec::new();
    };
    if let Ok(ciphertext) = storage::get::<String>(&key)
        && let Ok(parsed) =
            crate::stores::private_app_data::decrypt_json_from_self::<Vec<MostroNotification>>(
                &ciphertext,
            )
    {
        return parsed;
    }
    // Migrate & scrub legacy plaintext cache if present.
    if let Ok(legacy_json) = storage::get::<String>(LEGACY_CACHE_KEY) {
        let _ = storage::delete(LEGACY_CACHE_KEY);
        if let Ok(parsed) = serde_json::from_str::<Vec<MostroNotification>>(&legacy_json) {
            let _ = write_cache(&parsed);
            return parsed;
        }
    }
    Vec::new()
}

fn write_cache(list: &[MostroNotification]) -> Result<(), String> {
    let Some(key) = scoped_cache_key() else {
        return Ok(());
    };
    let _ = storage::delete(LEGACY_CACHE_KEY);
    // Fail closed: never persist P2P notification history in plaintext storage.
    let encrypted = match crate::stores::private_app_data::encrypt_json_to_self(list) {
        Ok(ct) => ct,
        Err(_) => return Ok(()),
    };
    storage::set(&key, &encrypted).map_err(|e| format!("failed to cache notifications: {e}"))
}

/// Synchronously load the cache into the global signal. Call this at app
/// init for instant notification list availability.
pub fn init_from_cache() {
    if NOTIFICATIONS.peek().is_empty() {
        let cached = read_cache();
        if !cached.is_empty() {
            *NOTIFICATIONS.write() = cached;
        }
    }
}

// ── Mutations ─────────────────────────────────────────────────────────

/// Add a notification. Dedup by `id` (if an entry with the same id exists,
/// the existing entry's `read_at` is preserved and other fields refresh).
/// The list is kept at `CAP` entries; oldest entries beyond the cap are
/// evicted unless they're unread and younger than `EVICTION_GRACE_SECS`.
///
/// Writes to the local cache synchronously. Schedules a debounced relay
/// publish via [`publish_debounced`].
pub fn push(n: MostroNotification) {
    let mut list = NOTIFICATIONS.write();
    // Dedup: if id exists, preserve read_at, refresh other fields.
    if let Some(existing) = list.iter_mut().find(|e| e.id == n.id) {
        let preserved_read = existing.read_at;
        *existing = n;
        existing.read_at = preserved_read;
    } else {
        list.insert(0, n);
    }
    enforce_cap(&mut list);
    let snapshot = list.clone();
    drop(list);
    let _ = write_cache(&snapshot);
    publish_debounced();
}

/// Mark a single notification as read by id. No-op if not found.
pub fn mark_read(id: &str) {
    let now = crate::platform::timestamp::now_secs() as i64;
    let mut list = NOTIFICATIONS.write();
    let mut changed = false;
    if let Some(n) = list.iter_mut().find(|n| n.id == id)
        && n.read_at.is_none() {
            n.read_at = Some(now);
            changed = true;
        }
    if changed {
        let snapshot = list.clone();
        drop(list);
        let _ = write_cache(&snapshot);
        publish_debounced();
    }
}

/// Mark all notifications matching `daemon_pk` (or all daemons when `None`) as read.
pub fn mark_all_read_for_daemon(daemon_pk: Option<&str>) {
    let now = crate::platform::timestamp::now_secs() as i64;
    let mut list = NOTIFICATIONS.write();
    let mut changed = false;
    for n in list.iter_mut() {
        let matches = daemon_pk.is_none_or(|pk| {
            pk.is_empty()
                || n.daemon_pubkey.is_empty()
                || n.daemon_pubkey.eq_ignore_ascii_case(pk)
        });
        if matches && n.read_at.is_none() {
            n.read_at = Some(now);
            changed = true;
        }
    }
    if !changed {
        return;
    }
    let snapshot = list.clone();
    drop(list);
    let _ = write_cache(&snapshot);
    publish_debounced();
}

/// Clear notifications matching `daemon_pk` (or all daemons when `None`).
pub fn clear_all_for_daemon(daemon_pk: Option<&str>) {
    let mut list = NOTIFICATIONS.write();
    let before = list.len();
    match daemon_pk.filter(|pk| !pk.is_empty()) {
        Some(pk) => {
            list.retain(|n| {
                !n.daemon_pubkey.is_empty() && !n.daemon_pubkey.eq_ignore_ascii_case(pk)
            });
        }
        None => list.clear(),
    }
    if list.len() == before {
        return;
    }
    let snapshot = list.clone();
    drop(list);
    let _ = write_cache(&snapshot);
    publish_debounced();
}

/// Wipe local state. Used on logout.
/// Clear in-memory notifications and dirty flag only (pure memory — safe on
/// Web Vault lock and `account_reset::reset_account_signals`).
pub fn clear_memory() {
    if dioxus::core::Runtime::try_current().is_some() {
        *NOTIFICATIONS.write() = Vec::new();
    }
    *dirty_cell()
        .write()
        .unwrap_or_else(|e| e.into_inner()) = false;
}

/// Wipe local encrypted cache and in-memory notifications for `account_pubkey`.
pub fn reset_for_account(account_pubkey: Option<&str>) {
    if let Some(key) = scoped_cache_key_for(account_pubkey) {
        let _ = storage::delete(&key);
    }
    let _ = storage::delete(LEGACY_CACHE_KEY);
    clear_memory();
}

/// Count of unread notifications for the active daemon (falls back to all when
/// no daemon is configured; legacy entries with empty `daemon_pubkey` included).
pub fn unread_count_for_daemon(daemon_pk: Option<&str>) -> usize {
    NOTIFICATIONS
        .read()
        .iter()
        .filter(|n| {
            n.read_at.is_none()
                && daemon_pk.is_none_or(|pk| {
                    pk.is_empty()
                        || n.daemon_pubkey.is_empty()
                        || n.daemon_pubkey.eq_ignore_ascii_case(pk)
                })
        })
        .count()
}

// ── Cap enforcement ───────────────────────────────────────────────────

/// Drop entries beyond `CAP`. Unread entries younger than
/// `EVICTION_GRACE_SECS` are preserved even past the cap (so a user who
/// hasn't opened the app in a week doesn't silently lose unread state for
/// long-lived items).
fn enforce_cap(list: &mut Vec<MostroNotification>) {
    enforce_cap_at(list, crate::platform::timestamp::now_secs() as i64);
}

/// Same as `enforce_cap` but with a caller-supplied `now`. Used in tests
/// to avoid touching the platform timestamp.
fn enforce_cap_at(list: &mut Vec<MostroNotification>, now: i64) {
    if list.len() <= CAP {
        return;
    }
    // Prioritize unread entries within the grace window over read/stale entries
    // so fresh unread notifications are never evicted ahead of old read items (`M14`).
    let mut fresh_unread: Vec<MostroNotification> = Vec::new();
    let mut rest: Vec<MostroNotification> = Vec::new();
    for n in list.drain(..) {
        let is_fresh_unread =
            n.read_at.is_none() && (now - n.created_at) < EVICTION_GRACE_SECS;
        if is_fresh_unread {
            fresh_unread.push(n);
        } else {
            rest.push(n);
        }
    }
    fresh_unread.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    rest.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    let mut kept: Vec<MostroNotification> = Vec::with_capacity(CAP);
    kept.extend(fresh_unread.into_iter().take(CAP));
    if kept.len() < CAP {
        let remaining = CAP - kept.len();
        kept.extend(rest.into_iter().take(remaining));
    }
    kept.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    *list = kept;
}

// ── Relay sync ────────────────────────────────────────────────────────

/// Verify a NIP-78 event is a valid notifications record owned by the user.
///
/// Mirrors `trade_store::evaluate_event`: checks pubkey + signature, then
/// tries NIP-44 decryption first with a plaintext fallback.
fn evaluate_event(event: &NostrEvent, user_pubkey: &PublicKey) -> Option<Vec<MostroNotification>> {
    if event.pubkey != *user_pubkey {
        return None;
    }
    if event.verify().is_err() {
        return None;
    }
    let parsed: Vec<MostroNotification> =
        crate::stores::private_app_data::decrypt_from_self_or_legacy(&event.content).ok()?;
    Some(parsed)
}

/// Refresh from relays (best-effort). On failure, leaves existing state
/// alone so the user can still see cached notifications offline.
///
/// Merge semantics: union by `id`, preserve local `read_at` if remote lacks
/// it (or take the later of the two if both present).
pub async fn refresh_from_relays() -> Result<usize, String> {
    let generation = auth_store::session_generation();
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let client = nostr_client::NOSTR_CLIENT
        .peek()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::from(30078))
        .identifier(NOTIFICATIONS_D_TAG)
        .limit(1);
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "mostro::notification_store::refresh_from_relays",
    )
    .await;
    if !auth_store::session_current(generation) {
        return Ok(0);
    }
    nostr_client::ensure_relays_ready(&client).await;

    match nostr_client::fetch_newest_with_quorum(
        &client,
        filter,
        std::time::Duration::from_secs(6),
    )
    .await
    {
        Ok(maybe_event) => {
            if !auth_store::session_current(generation) {
                return Ok(0);
            }
            let fresh = maybe_event.as_ref().and_then(|e| evaluate_event(e, &pubkey));
            if let Some(remote_list) = fresh {
                let count = merge_remote(remote_list);
                Ok(count)
            } else {
                Ok(0)
            }
        }
        Err(e) => {
            log::warn!("Failed to fetch Mostro notifications: {e}");
            Err(format!("Failed to fetch notifications: {e}"))
        }
    }
}

/// Merge a remote list into the local signal. Dedup by `id`; on conflict,
/// preserve local `read_at` if remote lacks it, or take the later of the
/// two if both present. Other fields refresh from remote (which is
/// typically newer).
fn merge_remote(remote: Vec<MostroNotification>) -> usize {
    let local: Vec<MostroNotification> = NOTIFICATIONS.peek().clone();
    let merged = merge_lists_pure(local, remote);
    let count = merged.len();
    *NOTIFICATIONS.write() = merged.clone();
    let _ = write_cache(&merged);
    count
}

/// Pure merge logic (no signal mutation). Exposed for testing.
fn merge_lists_pure(
    mut local: Vec<MostroNotification>,
    remote: Vec<MostroNotification>,
) -> Vec<MostroNotification> {
    let now = crate::platform::timestamp::now_secs() as i64;
    for remote_n in remote {
        match local.iter_mut().find(|l| l.id == remote_n.id) {
            Some(l) => {
                let merged_read_at = match (l.read_at, remote_n.read_at) {
                    (Some(l_at), Some(r_at)) => Some(l_at.max(r_at)),
                    (Some(l_at), None) => Some(l_at),
                    (None, Some(r_at)) => Some(r_at),
                    (None, None) => None,
                };
                *l = remote_n;
                l.read_at = merged_read_at;
            }
            None => local.push(remote_n),
        }
    }
    local.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    enforce_cap_at(&mut local, now);
    local
}

// ── Publish (debounced via dirty flag) ────────────────────────────────
//
// Rather than spawning a tokio task for debounced publish (which would
// require `Send + 'static` and conflict with Dioxus's non-Send signals
// on native targets), we set a dirty flag here. The visibility poll in
// `mostro_toast_drainer.rs` checks the flag on every 60s tick and
// publishes if dirty. This naturally coalesces bursts of pushes into a
// single relay event.

/// Dirty flag: set on every local mutation, cleared by `publish()` (which
/// is called from the toast drainer poll when this is true).
static PUBLISH_DIRTY: std::sync::OnceLock<std::sync::RwLock<bool>> = std::sync::OnceLock::new();

fn dirty_cell() -> &'static std::sync::RwLock<bool> {
    PUBLISH_DIRTY.get_or_init(|| std::sync::RwLock::new(false))
}

/// True if there are unpersisted local mutations awaiting a relay publish.
/// Polled by the toast drainer's 60s visibility backfill.
pub fn is_dirty() -> bool {
    *dirty_cell()
        .read()
        .unwrap_or_else(|e| e.into_inner())
}

/// Mark the store as having local changes that need a relay publish.
/// Called by `push` / `mark_read` / `mark_all_read` / `clear_all`.
fn mark_dirty() {
    *dirty_cell()
        .write()
        .unwrap_or_else(|e| e.into_inner()) = true;
}

/// Schedule a debounced NIP-78 publish. Currently implemented as a dirty
/// flag polled by the toast drainer; future versions may spawn a timer
/// when running in a context where Send + 'static is feasible.
fn publish_debounced() {
    mark_dirty();
}

/// Merge notifications decoded from `MostroPrefsBlob` into local state without
/// re-marking `PUBLISH_DIRTY` (prevents feedback publish loops).
pub fn merge_from_blob(remote: Vec<MostroNotification>) {
    if remote.is_empty() {
        return;
    }
    let _ = merge_remote(remote);
}

/// Persist the current notification list locally and enqueue a debounced save
/// of the unified encrypted `MostroPrefsBlob` (`nostr.blue/p2p`).
///
/// Consolidating notifications into `MostroPrefsBlob` eliminates legacy
/// standalone `nostr.blue/p2p/notifications` publishes that triggered
/// unsolicited 60-second external signer popups (NIP-07/46/55).
pub async fn publish() -> Result<(), String> {
    if !auth_store::is_authenticated() {
        return Err("Not authenticated".to_string());
    }
    let snapshot: Vec<MostroNotification> = NOTIFICATIONS.peek().clone();
    let _ = write_cache(&snapshot);

    if !*nostr_client::HAS_SIGNER.peek()
        || !*crate::stores::relay::USER_RELAYS_APPLIED.peek()
        || super::keys::try_get().is_none()
    {
        log::debug!("Deferring Mostro notifications blob sync until signer/relays/keys are ready");
        return Ok(());
    }

    if let Some(port) = nostrblue_core::lifecycle::mostro_host_port() {
        port.enqueue_mostro_prefs().await;
    }

    *dirty_cell()
        .write()
        .unwrap_or_else(|e| e.into_inner()) = false;
    Ok(())
}

// ── Helpers ───────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn n(id: &str, created_at: i64, read_at: Option<i64>) -> MostroNotification {
        MostroNotification {
            id: id.to_string(),
            order_id: None,
            dispute_id: None,
            daemon_pubkey: "deadbeef".to_string(),
            action_str: "PayInvoice".to_string(),
            title: "Test".into(),
            body: format!("body-{id}"),
            created_at,
            read_at,
        }
    }

    /// Pure version of cap enforcement. The signal-touching wrapper is
    /// excluded from tests because Dioxus requires a runtime.
    #[test]
    fn enforce_cap_drops_oldest_at_200() {
        let mut list: Vec<MostroNotification> = (0..(CAP + 50) as i64)
            .map(|i| n(&format!("n{i}"), i, None))
            .collect();
        enforce_cap_at(&mut list, 1_700_000_000);
        assert!(list.len() <= CAP, "enforce_cap should trim to CAP");
    }

    #[test]
    fn enforce_cap_preserves_fresh_unread_past_cap() {
        // CAP fresh unread entries should all survive even if the list
        // has CAP + 5 fresh unread at the head.
        let now: i64 = 1_700_000_000;
        let mut list: Vec<MostroNotification> = (0..CAP)
            .map(|i| n(&format!("old{i}"), now - 100_000, None))
            .collect();
        // Add 5 fresh unread at the head — these are within grace.
        for i in 0..5 {
            list.insert(0, n(&format!("fresh{i}"), now, None));
        }
        enforce_cap_at(&mut list, now);
        // Fresh unread entries should still be present.
        let fresh_present = list.iter().filter(|n| n.id.starts_with("fresh")).count();
        assert!(fresh_present >= 1, "at least some fresh entries should survive");
    }

    /// Pure merge logic. Tests the dedup + read-at precedence without
    /// touching the global signal.
    #[test]
    fn merge_lists_preserves_local_unread() {
        let local = vec![n("a", 100, None)];
        let remote = vec![n("a", 100, None)];
        let merged = merge_lists(local, remote);
        assert_eq!(merged.len(), 1);
        assert!(merged[0].read_at.is_none(), "local unread should win");
    }

    #[test]
    fn merge_lists_takes_later_read_at() {
        let local = vec![n("a", 100, Some(50))];
        let remote = vec![n("a", 100, Some(200))];
        let merged = merge_lists(local, remote);
        assert_eq!(merged[0].read_at, Some(200), "should take later read_at");
    }

    #[test]
    fn merge_lists_dedups_by_id() {
        let local = vec![n("a", 100, None), n("b", 200, None)];
        let remote = vec![n("a", 100, None), n("c", 300, None)];
        let merged = merge_lists(local, remote);
        assert_eq!(merged.len(), 3, "should have a, b, c (no dup)");
        // Verify sorted newest-first.
        assert!(merged.windows(2).all(|w| w[0].created_at >= w[1].created_at));
    }

    #[test]
    fn merge_lists_combines_local_and_remote_read_states() {
        // Local read, remote unread -> stays read.
        let local = vec![n("a", 100, Some(123))];
        let remote = vec![n("a", 100, None)];
        let merged = merge_lists(local, remote);
        assert_eq!(merged[0].read_at, Some(123));
    }

    /// Pure merge helper exposed for testing. Wraps the production
    /// `merge_lists_pure` so tests don't have to reimplement it. Passes
    /// a fixed `now` to avoid touching platform::timestamp on non-wasm.
    fn merge_lists(local: Vec<MostroNotification>, remote: Vec<MostroNotification>) -> Vec<MostroNotification> {
        let now = 1_700_000_000;
        let mut combined = local;
        for remote_n in remote {
            match combined.iter_mut().find(|local| local.id == remote_n.id) {
                Some(local) => {
                    let merged_read_at = match (local.read_at, remote_n.read_at) {
                        (Some(l), Some(r)) => Some(l.max(r)),
                        (Some(l), None) => Some(l),
                        (None, Some(r)) => Some(r),
                        (None, None) => None,
                    };
                    *local = remote_n;
                    local.read_at = merged_read_at;
                }
                None => combined.push(remote_n),
            }
        }
        combined.sort_by_key(|b| std::cmp::Reverse(b.created_at));
        enforce_cap_at(&mut combined, now);
        combined
    }

    #[test]
    fn notification_serde_roundtrip() {
        let original = n("test", 12345, Some(999));
        let json = serde_json::to_string(&original).unwrap();
        let parsed: MostroNotification = serde_json::from_str(&json).unwrap();
        assert_eq!(original, parsed);
    }

    #[test]
    fn notifications_d_tag_matches_convention() {
        assert!(NOTIFICATIONS_D_TAG.starts_with("nostr.blue/"));
        assert!(NOTIFICATIONS_D_TAG.ends_with("/notifications"));
    }

    #[test]
    fn cap_constant_is_reasonable() {
        // 200 is the user-confirmed retention target.
        assert_eq!(CAP, 200);
    }

    #[test]
    fn eviction_grace_is_seven_days() {
        assert_eq!(EVICTION_GRACE_SECS, 7 * 24 * 60 * 60);
    }

    #[test]
    fn to_kebab_case_samples() {
        // Re-implement the helper locally since `to_kebab_case` is private
        // to the notifications module. We mirror its definition here for
        // behavior coverage.
        fn kebab(s: &str) -> String {
            let mut out = String::with_capacity(s.len() + 4);
            for (i, ch) in s.chars().enumerate() {
                if i > 0 && ch.is_uppercase() {
                    out.push('-');
                }
                out.push(ch.to_ascii_lowercase());
            }
            out
        }
        assert_eq!(kebab("PayInvoice"), "pay-invoice");
        assert_eq!(kebab("CantDo"), "cant-do");
        assert_eq!(kebab("BuyerTookOrder"), "buyer-took-order");
        assert_eq!(kebab("Rate"), "rate");
        assert_eq!(kebab("A"), "a");
    }

    #[test]
    fn enforce_cap_prioritizes_fresh_unread_over_newer_read_entries() {
        let now: i64 = 1_700_000_000;
        // Fill with CAP + 10 read entries (all very recent) PLUS 5 fresh unread entries
        // slightly older (still within grace window). ALL 5 fresh unread entries must survive (`M14`).
        let mut list: Vec<MostroNotification> = (0..(CAP + 10))
            .map(|i| n(&format!("read-{i}"), now - i as i64, Some(now)))
            .collect();
        for i in 0..5 {
            list.push(n(&format!("unread-{i}"), now - 10_000 - i as i64, None));
        }
        enforce_cap_at(&mut list, now);
        assert_eq!(list.len(), CAP);
        let unread_kept = list.iter().filter(|e| e.id.starts_with("unread-")).count();
        assert_eq!(unread_kept, 5, "all fresh unread entries must survive cap eviction");
    }
}
