//! BackupConflictGuard: bounded per-account ring buffer and mass-drop conflict
//! detector for high-value replaceable Nostr lists.
//!
//! Protects six critical user lists from silent truncation, multi-device race
//! overwrites, or rogue external-client wipes:
//! - `kind 3` (`Kind::ContactList`) — Follows / Contacts (NIP-02)
//! - `kind 10000` (`Kind::MuteList`) — Mutes & Blocked Users (NIP-51, public + encrypted)
//! - `kind 10002` (`Kind::RelayList`) — NIP-65 General Relay List
//! - `kind 10003` (`Kind::Bookmarks`) — Bookmarks (NIP-51, public + encrypted)
//! - `kind 10050` (`Kind::InboxRelays`) — NIP-17 DM Inbox Relays
//! - `kind 10063` (`Kind::BlossomServerList`) — BUD-03 / NIP-B7 Blossom Servers
//!
//! Every observed version (inbound hydration or outbound publish) is archived as
//! a signed NIP-01 `Event` JSON snapshot in a per-account, per-list ring buffer
//! (`MAX_SNAPSHOTS_PER_LIST = 8`) persisted via `platform::storage`. Whenever a
//! newer event shrinks a list with at least `MASS_DROP_MIN_BASE_COUNT` (10) items
//! by strictly more than 50% (`new_count * 2 < base_count`), a reactive
//! [`ListConflictAlert`] is recorded so Settings can prompt one-click restoration.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use dioxus::prelude::*;
use nostr::prelude::*;
use nostr::event::Event;
use nostrblue_protocol::CompactSortExt;
use serde::{Deserialize, Serialize};

use crate::stores::{auth_store, nostr_client, publish_queue, relay};

/// Maximum signed event snapshots retained per `(pubkey, kind, d_tag)`.
pub const MAX_SNAPSHOTS_PER_LIST: usize = 8;

/// Minimum baseline item count required before flagging a >50% drop as a conflict.
pub const MASS_DROP_MIN_BASE_COUNT: usize = 10;

/// Maximum active conflict alerts held in memory.
const MAX_CONFLICT_ALERTS: usize = 32;

/// Per-account `platform::storage` key prefix.
const STORAGE_KEY_PREFIX: &str = "nostr_blue_list_backup_v1/";

/// The six high-value replaceable list kinds protected by `BackupConflictGuard`.
pub const GUARDED_LIST_KINDS: [u16; 6] = [3, 10000, 10002, 10003, 10050, 10063];

/// Returns `true` when `kind` is one of the six guarded list kinds.
pub fn is_guarded_kind(kind: Kind) -> bool {
    matches!(kind.as_u16(), 3 | 10000 | 10002 | 10003 | 10050 | 10063)
}

/// Human-readable label for a guarded list kind.
pub fn kind_display_name(kind: u16) -> &'static str {
    match kind {
        3 => "Contacts (Follows)",
        10000 => "Mute & Block List",
        10002 => "Relay List (NIP-65)",
        10003 => "Bookmarks",
        10050 => "DM Inbox Relays (NIP-17)",
        10063 => "Blossom Media Servers",
        _ => "Replaceable List",
    }
}

/// Where a snapshot was observed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotSource {
    OutboundPublish,
    InboundHydration,
}

impl SnapshotSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::OutboundPublish => "Outbound publish",
            Self::InboundHydration => "Inbound sync",
        }
    }
}

fn default_true() -> bool {
    true
}

/// One archived signed NIP-01 list event snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSnapshot {
    pub event_id: String,
    pub pubkey: String,
    pub kind: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub d_tag: Option<String>,
    pub created_at: u64,
    pub item_count: usize,
    /// `false` when an encrypted list (`kind 10000` / `10003`) was archived
    /// before its NIP-44 private content was decrypted; mass-drop detection is
    /// skipped for incomplete counts so encrypted lists never false-alarm.
    #[serde(default = "default_true")]
    pub count_complete: bool,
    pub source: SnapshotSource,
    pub saved_at: u64,
    pub event_json: String,
}

/// Alert emitted when a newer version of a guarded list drops >50% of items
/// from a baseline of at least [`MASS_DROP_MIN_BASE_COUNT`] items.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListConflictAlert {
    pub id: String,
    pub pubkey: String,
    pub kind: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub d_tag: Option<String>,
    pub base_event_id: String,
    pub base_created_at: u64,
    pub base_count: usize,
    pub new_event_id: String,
    pub new_created_at: u64,
    pub new_count: usize,
    pub source: SnapshotSource,
    pub detected_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedAccountBackups {
    buckets: HashMap<String, Vec<ListSnapshot>>,
}

#[derive(Default)]
struct GuardMemoryState {
    /// Lowercase hex pubkey -> bucket map (`"{kind}:{d_tag}"` -> newest-first snapshots).
    snapshots_by_account: HashMap<String, HashMap<String, Vec<ListSnapshot>>>,
    /// Active conflict alerts for the current session.
    alerts: Vec<ListConflictAlert>,
}

static IN_MEMORY_STATE: LazyLock<Mutex<GuardMemoryState>> =
    LazyLock::new(|| Mutex::new(GuardMemoryState::default()));

/// Reactive list of active mass-drop conflict alerts for the signed-in account.
/// Cleared on logout via [`clear_account_state`] (`account_reset.rs`).
pub static LIST_CONFLICT_ALERTS: GlobalSignal<Vec<ListConflictAlert>> = Signal::global(Vec::new);

/// Monotonic version counter bumped whenever snapshots or alerts mutate so
/// Settings backup views refresh reactively. Cleared on logout.
pub static LIST_BACKUP_VERSION: GlobalSignal<u64> = Signal::global(|| 0);

/// Returns `true` when shrinking from `base_count` to `new_count` represents a
/// mass-drop conflict (`base_count >= 10` and strictly >50% loss).
pub fn is_mass_drop(base_count: usize, new_count: usize) -> bool {
    base_count >= MASS_DROP_MIN_BASE_COUNT && new_count.saturating_mul(2) < base_count
}

fn storage_key(pubkey_hex: &str) -> String {
    format!("{STORAGE_KEY_PREFIX}{}", pubkey_hex.trim().to_ascii_lowercase())
}

fn bucket_key(kind: u16, d_tag: Option<&str>) -> String {
    format!("{kind}:{}", d_tag.unwrap_or(""))
}

fn normalized_active_pubkey_hex() -> Option<String> {
    dioxus::core::Runtime::try_current()?;
    auth_store::get_pubkey()
        .and_then(|pk| crate::utils::nips::nip19::normalize_pubkey(&pk).ok())
        .map(|hex| hex.to_ascii_lowercase())
}

/// Count semantic list items in `event`, adding `decrypted_private_count` for
/// NIP-51 lists that store encrypted entries in `.content`.
///
/// Returns `(item_count, count_complete)`. When a NIP-51 encrypted list
/// (`kind 10000` or `kind 10003`) has non-empty `.content` and
/// `decrypted_private_count` is `None`, `count_complete` is `false`.
pub fn count_list_items(event: &Event, decrypted_private_count: Option<usize>) -> (usize, bool) {
    let public_count = match event.kind.as_u16() {
        3 => event.tags.iter().filter(|t| t.kind() == "p").count(),
        10000 => event
            .tags
            .iter()
            .filter(|t| matches!(t.kind(), "e" | "p" | "word" | "t"))
            .count(),
        10002 => event.tags.iter().filter(|t| t.kind() == "r").count(),
        10003 => event
            .tags
            .iter()
            .filter(|t| matches!(t.kind(), "e" | "a"))
            .count(),
        10050 => event
            .tags
            .iter()
            .filter(|t| matches!(t.kind(), "relay" | "r"))
            .count(),
        10063 => event.tags.iter().filter(|t| t.kind() == "server").count(),
        _ => event.tags.len(),
    };

    let supports_private_content = matches!(event.kind.as_u16(), 10000 | 10003);
    let has_encrypted_content = supports_private_content && !event.content.trim().is_empty();

    match decrypted_private_count {
        Some(private_count) => (public_count.saturating_add(private_count), true),
        None if has_encrypted_content => (public_count, false),
        None => (public_count, true),
    }
}

fn load_account_buckets_into(state: &mut GuardMemoryState, pubkey_hex: &str, load_from_disk: bool) {
    if state.snapshots_by_account.contains_key(pubkey_hex) {
        return;
    }
    let loaded = if load_from_disk {
        crate::platform::storage::get::<PersistedAccountBackups>(&storage_key(pubkey_hex))
            .map(|p| p.buckets)
            .unwrap_or_default()
    } else {
        HashMap::new()
    };
    state
        .snapshots_by_account
        .insert(pubkey_hex.to_string(), loaded);
}

fn sync_reactive_signals(alerts_snapshot: Vec<ListConflictAlert>) {
    if dioxus::core::Runtime::try_current().is_some() {
        *LIST_CONFLICT_ALERTS.write() = alerts_snapshot;
        LIST_BACKUP_VERSION.with_mut(|v| *v = v.saturating_add(1));
    }
}

/// Core state machine recording one snapshot for `account_pubkey_hex`.
///
/// Pure with respect to storage when `persist == false` so unit tests run
/// deterministically without touching disk or browser storage.
pub(crate) fn record_snapshot_for_account(
    account_pubkey_hex: &str,
    event: &Event,
    source: SnapshotSource,
    decrypted_private_count: Option<usize>,
    now_secs: u64,
    persist: bool,
) -> Option<ListConflictAlert> {
    if !is_guarded_kind(event.kind) {
        return None;
    }
    let account_pk = account_pubkey_hex.trim().to_ascii_lowercase();
    let event_pk = event.pubkey.to_hex().to_ascii_lowercase();
    if account_pk.is_empty() || event_pk != account_pk {
        return None;
    }
    let Ok(event_json) = serde_json::to_string(event) else {
        return None;
    };

    let kind_u16 = event.kind.as_u16();
    let d_tag = event.tags.identifier();
    let b_key = bucket_key(kind_u16, d_tag.as_deref());
    let event_id_hex = event.id.to_hex();
    let created_at = event.created_at.as_secs();
    let (item_count, count_complete) = count_list_items(event, decrypted_private_count);

    let (alert_created, alerts_snapshot, persisted_snapshot) = {
        let mut state = IN_MEMORY_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        load_account_buckets_into(&mut state, &account_pk, persist);

        // Compute active alert base IDs before mutating the bucket so mass-drop
        // bursts never evict the pre-drop recovery snapshot.
        let protected_base_ids: std::collections::HashSet<String> = state
            .alerts
            .iter()
            .filter(|a| a.pubkey == account_pk && a.kind == kind_u16 && a.d_tag == d_tag)
            .map(|a| a.base_event_id.clone())
            .collect();

        let bucket = state
            .snapshots_by_account
            .entry(account_pk.clone())
            .or_default()
            .entry(b_key.clone())
            .or_default();

        // Find the newest existing snapshot distinct from `event_id_hex` whose count is complete.
        let prev_baseline = bucket
            .iter()
            .filter(|s| s.event_id != event_id_hex && s.count_complete)
            .max_by_key(|s| (s.created_at, s.saved_at))
            .cloned();

        let mut new_alert: Option<ListConflictAlert> = None;
        if count_complete
            && let Some(ref base) = prev_baseline
            && created_at >= base.created_at
            && is_mass_drop(base.item_count, item_count)
        {
            let alert = ListConflictAlert {
                id: format!(
                    "{account_pk}:{kind_u16}:{}:{event_id_hex}",
                    d_tag.as_deref().unwrap_or("")
                ),
                pubkey: account_pk.clone(),
                kind: kind_u16,
                d_tag: d_tag.clone(),
                base_event_id: base.event_id.clone(),
                base_created_at: base.created_at,
                base_count: base.item_count,
                new_event_id: event_id_hex.clone(),
                new_created_at: created_at,
                new_count: item_count,
                source,
                detected_at: now_secs,
            };
            log::warn!(
                "BackupConflictGuard: mass-drop detected on kind {} ({} -> {} items, base={}, new={})",
                kind_u16,
                base.item_count,
                item_count,
                base.event_id,
                event_id_hex
            );
            new_alert = Some(alert);
        }

        if let Some(existing) = bucket.iter_mut().find(|s| s.event_id == event_id_hex) {
            if count_complete && (!existing.count_complete || item_count > existing.item_count) {
                existing.item_count = item_count;
                existing.count_complete = true;
            }
        } else {
            bucket.push(ListSnapshot {
                event_id: event_id_hex,
                pubkey: account_pk.clone(),
                kind: kind_u16,
                d_tag: d_tag.clone(),
                created_at,
                item_count,
                count_complete,
                source,
                saved_at: now_secs,
                event_json,
            });
        }

        // Sort newest-first by `(created_at, saved_at, event_id)`.
        bucket.sort_compact_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.saved_at.cmp(&a.saved_at))
                .then_with(|| a.event_id.cmp(&b.event_id))
        });

        let new_alert_base_id = new_alert.as_ref().map(|a| a.base_event_id.as_str());
        while bucket.len() > MAX_SNAPSHOTS_PER_LIST {
            // Drop the oldest non-protected snapshot first so recovery bases stay intact.
            let drop_idx = bucket
                .iter()
                .rposition(|snap| {
                    !protected_base_ids.contains(&snap.event_id)
                        && new_alert_base_id != Some(snap.event_id.as_str())
                })
                .unwrap_or(bucket.len() - 1);
            bucket.remove(drop_idx);
        }

        if let Some(ref alert) = new_alert
            && !state.alerts.iter().any(|existing| existing.id == alert.id)
        {
            if state.alerts.len() >= MAX_CONFLICT_ALERTS {
                state.alerts.remove(0);
            }
            state.alerts.push(alert.clone());
        }

        let persisted = if persist {
            state
                .snapshots_by_account
                .get(&account_pk)
                .map(|buckets| PersistedAccountBackups {
                    buckets: buckets.clone(),
                })
        } else {
            None
        };
        let alerts_for_ui = state.alerts.clone();
        (new_alert, alerts_for_ui, persisted)
    };

    if let Some(to_persist) = persisted_snapshot
        && let Err(e) = crate::platform::storage::set(&storage_key(&account_pk), &to_persist)
    {
        log::debug!("BackupConflictGuard: failed to persist snapshots for {account_pk}: {e}");
    }

    if persist {
        sync_reactive_signals(alerts_snapshot);
    }

    alert_created
}

/// Record an outbound signed replaceable list event before/during publishing.
///
/// Only archives events belonging to the currently active signed-in account
/// and matching one of [`GUARDED_LIST_KINDS`].
pub fn observe_outbound_event(event: &Event, decrypted_private_count: Option<usize>) {
    if !is_guarded_kind(event.kind) {
        return;
    }
    let account_pk = normalized_active_pubkey_hex()
        .unwrap_or_else(|| event.pubkey.to_hex().to_ascii_lowercase());
    let now = crate::platform::timestamp::now_secs();
    let _ = record_snapshot_for_account(
        &account_pk,
        event,
        SnapshotSource::OutboundPublish,
        decrypted_private_count,
        now,
        true,
    );
}

/// Record an inbound hydrated list event fetched from relays or local DB.
///
/// Strictly scoped to the currently signed-in account: viewing another user's
/// contacts or relay list is silently ignored.
pub fn observe_inbound_event(event: &Event, decrypted_private_count: Option<usize>) {
    if !is_guarded_kind(event.kind) {
        return;
    }
    let Some(account_pk) = normalized_active_pubkey_hex() else {
        return;
    };
    if !event.pubkey.to_hex().eq_ignore_ascii_case(&account_pk) {
        return;
    }
    let now = crate::platform::timestamp::now_secs();
    let _ = record_snapshot_for_account(
        &account_pk,
        event,
        SnapshotSource::InboundHydration,
        decrypted_private_count,
        now,
        true,
    );
}

/// Return all archived snapshots for `pubkey_hex`, sorted newest-first.
pub fn list_snapshots_for_account(pubkey_hex: &str) -> Vec<ListSnapshot> {
    let account_pk = pubkey_hex.trim().to_ascii_lowercase();
    if account_pk.is_empty() {
        return Vec::new();
    }
    let mut state = IN_MEMORY_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    load_account_buckets_into(&mut state, &account_pk, true);
    let mut all: Vec<ListSnapshot> = state
        .snapshots_by_account
        .get(&account_pk)
        .map(|buckets| buckets.values().flatten().cloned().collect())
        .unwrap_or_default();
    all.sort_compact_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.saved_at.cmp(&a.saved_at))
            .then_with(|| a.kind.cmp(&b.kind))
    });
    all
}

/// Return all archived snapshots for the currently signed-in account.
pub fn list_snapshots_for_active_account() -> Vec<ListSnapshot> {
    let Some(pk) = normalized_active_pubkey_hex() else {
        return Vec::new();
    };
    list_snapshots_for_account(&pk)
}

/// Look up a specific snapshot by `(pubkey_hex, event_id)`.
pub fn find_snapshot_by_id(pubkey_hex: &str, event_id: &str) -> Option<ListSnapshot> {
    list_snapshots_for_account(pubkey_hex)
        .into_iter()
        .find(|s| s.event_id == event_id)
}

/// Return active mass-drop conflict alerts for `pubkey_hex`.
pub fn active_alerts_for_account(pubkey_hex: &str) -> Vec<ListConflictAlert> {
    let account_pk = pubkey_hex.trim().to_ascii_lowercase();
    IN_MEMORY_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .alerts
        .iter()
        .filter(|a| a.pubkey == account_pk)
        .cloned()
        .collect()
}

/// Dismiss a single conflict alert by its `id`.
pub fn dismiss_alert(alert_id: &str) {
    let alerts_snapshot = {
        let mut state = IN_MEMORY_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.alerts.retain(|a| a.id != alert_id);
        state.alerts.clone()
    };
    sync_reactive_signals(alerts_snapshot);
}

fn dismiss_alerts_for_list(pubkey_hex: &str, kind: u16, d_tag: Option<&str>) {
    let account_pk = pubkey_hex.trim().to_ascii_lowercase();
    let alerts_snapshot = {
        let mut state = IN_MEMORY_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .alerts
            .retain(|a| !(a.pubkey == account_pk && a.kind == kind && a.d_tag.as_deref() == d_tag));
        state.alerts.clone()
    };
    sync_reactive_signals(alerts_snapshot);
}

/// Pure helper constructing a re-signable `EventBuilder` from `snapshot` with a
/// strictly monotonic `created_at` timestamp so relays accept it over every
/// previously seen version.
pub fn build_restore_event_builder(
    snapshot: &ListSnapshot,
    newest_seen_ts: u64,
    now_secs: u64,
) -> Result<EventBuilder, String> {
    let parsed: Event = serde_json::from_str(&snapshot.event_json)
        .map_err(|e| format!("Corrupt snapshot JSON: {e}"))?;
    parsed
        .verify()
        .map_err(|e| format!("Snapshot failed signature verification: {e}"))?;
    if !is_guarded_kind(parsed.kind) || parsed.kind.as_u16() != snapshot.kind {
        return Err(format!(
            "Snapshot kind mismatch (expected {}, got {})",
            snapshot.kind,
            parsed.kind.as_u16()
        ));
    }
    let floor_ts = newest_seen_ts.max(parsed.created_at.as_secs());
    let next_ts = nostrblue_protocol::event::next_monotonic_created_at(floor_ts, now_secs);
    Ok(EventBuilder::new(parsed.kind, parsed.content.clone())
        .tags(parsed.tags.iter().cloned())
        .custom_created_at(next_ts))
}

fn queue_event_type_for_kind(kind: u16) -> publish_queue::types::QueueEventType {
    use publish_queue::types::QueueEventType;
    match kind {
        3 => QueueEventType::Contacts,
        10000 => QueueEventType::Mute,
        10002 | 10050 => QueueEventType::RelayList,
        10003 => QueueEventType::Bookmark,
        10063 => QueueEventType::Media,
        other => QueueEventType::Other(format!("list_{other}")),
    }
}

/// Restore an archived [`ListSnapshot`] by re-signing its tags & content with a
/// fresh strictly monotonic `created_at`, publishing through `publish_queue`,
/// and additionally advertising `kind 10002` / `10050` directly to DISCOVERY
/// indexers.
pub async fn restore_list_snapshot(snapshot: &ListSnapshot) -> Result<Event, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in with an active signer to restore a list snapshot".to_string());
    }
    let session_gen = auth_store::session_generation();
    let active_pk_hex = normalized_active_pubkey_hex().ok_or("Not signed in")?;
    if !snapshot.pubkey.eq_ignore_ascii_case(&active_pk_hex) {
        return Err("Snapshot belongs to a different account".to_string());
    }
    let expected_pk =
        PublicKey::from_hex(&active_pk_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;

    // Compute the highest known timestamp across local snapshots and local DB.
    let mut newest_seen_ts = snapshot.created_at;
    for existing in list_snapshots_for_account(&active_pk_hex) {
        if existing.kind == snapshot.kind && existing.d_tag == snapshot.d_tag {
            newest_seen_ts = newest_seen_ts.max(existing.created_at);
        }
    }
    let mut db_filter = Filter::new()
        .author(expected_pk)
        .kind(Kind::from(snapshot.kind))
        .limit(5);
    if let Some(ref d) = snapshot.d_tag {
        db_filter = db_filter.identifier(d.as_str());
    }
    if let Ok(db_events) = client.database().query(db_filter).await {
        for ev in db_events {
            newest_seen_ts = newest_seen_ts.max(ev.created_at.as_secs());
        }
    }

    if !auth_store::session_current(session_gen) {
        return Err("Account session changed during restore".to_string());
    }

    let now_secs = crate::platform::timestamp::now_secs();
    let builder = build_restore_event_builder(snapshot, newest_seen_ts, now_secs)?;
    let restored = publish_queue::enqueue_builder_for_session(
        builder,
        queue_event_type_for_kind(snapshot.kind),
        Some(expected_pk),
        session_gen,
        None,
    )
    .await?;

    // Advertise restored kind 10002 / 10050 immediately to DISCOVERY indexers.
    if matches!(restored.kind.as_u16(), 10002 | 10050) {
        let _ = relay::nip65::publish_event_to_indexers(&client, &restored).await;
    }

    // Refresh local in-memory caches so the UI reflects the restored state immediately.
    match restored.kind.as_u16() {
        3 => {
            nostr_client::invalidate_contacts_cache();
        }
        10000 => {
            nostr_client::invalidate_mute_block_cache();
        }
        10002 => {
            let parsed_relays = relay::nip65::parse_relay_list_event(&restored);
            if dioxus::core::Runtime::try_current().is_some() {
                let mut meta = relay::USER_RELAY_METADATA
                    .peek()
                    .clone()
                    .unwrap_or_default();
                meta.relays = parsed_relays;
                meta.updated_at = restored.created_at.as_secs();
                *relay::USER_RELAY_METADATA.write() = Some(meta);
                crate::services::admission_policy::refresh_relay_mirrors();
            }
        }
        10050 => {
            let parsed_dm = relay::nip65::parse_dm_relay_list(&restored);
            if dioxus::core::Runtime::try_current().is_some() {
                let mut meta = relay::USER_RELAY_METADATA
                    .peek()
                    .clone()
                    .unwrap_or_default();
                meta.dm_relays = parsed_dm;
                meta.dm_relays_updated_at = restored.created_at.as_secs();
                *relay::USER_RELAY_METADATA.write() = Some(meta);
                crate::services::admission_policy::refresh_relay_mirrors();
            }
        }
        10063 => {
            let servers = crate::stores::media::blossom_store::parse_server_tags(&restored.tags);
            if !servers.is_empty() && dioxus::core::Runtime::try_current().is_some() {
                crate::stores::media::blossom_store::set_servers(servers);
            }
        }
        _ => {}
    }

    dismiss_alerts_for_list(&active_pk_hex, snapshot.kind, snapshot.d_tag.as_deref());
    Ok(restored)
}

/// Serialize all archived snapshots for `pubkey_hex` as pretty-printed JSON.
pub fn export_snapshots_json(pubkey_hex: &str) -> Result<String, String> {
    let snapshots = list_snapshots_for_account(pubkey_hex);
    serde_json::to_string_pretty(&snapshots)
        .map_err(|e| format!("Failed to serialize list snapshots: {e}"))
}

/// Reset all in-memory snapshot caches and conflict alerts on logout/account switch.
///
/// Per-pubkey snapshots in `platform::storage` remain strictly keyed by
/// `pubkey_hex` so a user logging back in retains recovery history while the
/// next account never sees the outgoing account's state in memory.
pub fn clear_account_state() {
    {
        let mut state = IN_MEMORY_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.snapshots_by_account.clear();
        state.alerts.clear();
    }
    if dioxus::core::Runtime::try_current().is_some() {
        *LIST_CONFLICT_ALERTS.write() = Vec::new();
        *LIST_BACKUP_VERSION.write() = 0;
    }
}

/// Hooks for the central `account_reset` contract test.
#[cfg(any(test, feature = "test-support"))]
pub mod account_state_test_hooks {
    use super::*;

    pub fn seed() {
        let keys = Keys::generate();
        let pk_hex = keys.public_key().to_hex();
        let alert = ListConflictAlert {
            id: format!("{pk_hex}:3::seed"),
            pubkey: pk_hex.clone(),
            kind: 3,
            d_tag: None,
            base_event_id: "aa".repeat(32),
            base_created_at: 1_700_000_000,
            base_count: 20,
            new_event_id: "bb".repeat(32),
            new_created_at: 1_700_000_100,
            new_count: 2,
            source: SnapshotSource::InboundHydration,
            detected_at: 1_700_000_101,
        };
        {
            let mut state = IN_MEMORY_STATE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.alerts.push(alert.clone());
            state.snapshots_by_account.insert(pk_hex, HashMap::new());
        }
        if dioxus::core::Runtime::try_current().is_some() {
            *LIST_CONFLICT_ALERTS.write() = vec![alert];
            *LIST_BACKUP_VERSION.write() = 7;
        }
    }

    pub fn is_empty() -> bool {
        let state = IN_MEMORY_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let signals_empty = if dioxus::core::Runtime::try_current().is_some() {
            LIST_CONFLICT_ALERTS.peek().is_empty() && *LIST_BACKUP_VERSION.peek() == 0
        } else {
            true
        };
        state.snapshots_by_account.is_empty() && state.alerts.is_empty() && signals_empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    fn signed_contact_list(keys: &Keys, count: usize, created_at: u64) -> Event {
        let tags: Vec<Tag> = (0..count)
            .map(|_| Tag::public_key(Keys::generate().public_key()))
            .collect();
        EventBuilder::new(Kind::ContactList, "")
            .tags(tags)
            .custom_created_at(Timestamp::from(created_at))
            .finalize(keys)
            .expect("sign contact list")
    }

    fn signed_mute_list(
        keys: &Keys,
        public_count: usize,
        content: &str,
        created_at: u64,
    ) -> Event {
        let tags: Vec<Tag> = (0..public_count)
            .map(|i| Tag::custom("word", [format!("word-{i}")]))
            .collect();
        EventBuilder::new(Kind::MuteList, content)
            .tags(tags)
            .custom_created_at(Timestamp::from(created_at))
            .finalize(keys)
            .expect("sign mute list")
    }

    fn read_in_memory_snapshots(pk_hex: &str, kind: u16) -> Vec<ListSnapshot> {
        let state = IN_MEMORY_STATE.lock().unwrap_or_else(|e| e.into_inner());
        state
            .snapshots_by_account
            .get(&pk_hex.to_ascii_lowercase())
            .and_then(|b| b.get(&bucket_key(kind, None)))
            .cloned()
            .unwrap_or_default()
    }

    #[test]
    fn ring_buffer_caps_at_eight_snapshots_per_list() {
        let keys = Keys::generate();
        let pk_hex = keys.public_key().to_hex();

        for i in 0..12u64 {
            let ev = signed_contact_list(&keys, 12 + i as usize, 1_700_000_000 + i * 10);
            let alert = record_snapshot_for_account(
                &pk_hex,
                &ev,
                SnapshotSource::OutboundPublish,
                None,
                1_700_000_000 + i * 10,
                false,
            );
            assert!(alert.is_none());
        }

        let snaps = read_in_memory_snapshots(&pk_hex, 3);
        assert_eq!(snaps.len(), MAX_SNAPSHOTS_PER_LIST);
        // Newest-first ordering: highest timestamp at index 0.
        assert_eq!(snaps[0].created_at, 1_700_000_110);
        assert_eq!(snaps[7].created_at, 1_700_000_040);
    }

    #[test]
    fn mass_drop_triggers_alert_when_base_at_least_ten_and_over_half_lost() {
        let keys = Keys::generate();
        let pk_hex = keys.public_key().to_hex();

        let base = signed_contact_list(&keys, 20, 1_700_000_100);
        assert!(
            record_snapshot_for_account(
                &pk_hex,
                &base,
                SnapshotSource::InboundHydration,
                None,
                1_700_000_105,
                false,
            )
            .is_none()
        );

        // 50% exactly (20 -> 10) is NOT strictly >50% loss.
        let half = signed_contact_list(&keys, 10, 1_700_000_200);
        assert!(
            record_snapshot_for_account(
                &pk_hex,
                &half,
                SnapshotSource::OutboundPublish,
                None,
                1_700_000_205,
                false,
            )
            .is_none()
        );

        // 10 -> 4 (60% drop) triggers a mass-drop conflict alert.
        let wiped = signed_contact_list(&keys, 4, 1_700_000_300);
        let alert = record_snapshot_for_account(
            &pk_hex,
            &wiped,
            SnapshotSource::InboundHydration,
            None,
            1_700_000_305,
            false,
        )
        .expect("expected mass-drop conflict alert");
        assert_eq!(alert.kind, 3);
        assert_eq!(alert.base_count, 10);
        assert_eq!(alert.new_count, 4);
        assert_eq!(alert.base_event_id, half.id.to_hex());
        assert_eq!(alert.new_event_id, wiped.id.to_hex());
        assert!(
            active_alerts_for_account(&pk_hex)
                .iter()
                .any(|a| a.id == alert.id)
        );
    }

    #[test]
    fn no_false_alert_on_small_lists_below_ten() {
        let keys = Keys::generate();
        let pk_hex = keys.public_key().to_hex();

        let small = signed_contact_list(&keys, 9, 1_700_001_000);
        assert!(
            record_snapshot_for_account(
                &pk_hex,
                &small,
                SnapshotSource::InboundHydration,
                None,
                1_700_001_001,
                false,
            )
            .is_none()
        );

        let cleared = signed_contact_list(&keys, 0, 1_700_001_100);
        assert!(
            record_snapshot_for_account(
                &pk_hex,
                &cleared,
                SnapshotSource::OutboundPublish,
                None,
                1_700_001_101,
                false,
            )
            .is_none()
        );
        assert!(active_alerts_for_account(&pk_hex).is_empty());
    }

    #[test]
    fn private_mute_list_counts_encrypted_entries_and_avoids_undecrypted_false_alerts() {
        let keys = Keys::generate();
        let pk_hex = keys.public_key().to_hex();

        let base = signed_mute_list(&keys, 2, "ciphertext-v1", 1_700_002_000);
        assert!(
            record_snapshot_for_account(
                &pk_hex,
                &base,
                SnapshotSource::InboundHydration,
                Some(18), // 2 public + 18 private = 20 total
                1_700_002_001,
                false,
            )
            .is_none()
        );

        // Archiving raw encrypted event without decrypted count must NOT fire a bogus 20 -> 0 alert.
        let next_encrypted = signed_mute_list(&keys, 0, "ciphertext-v2", 1_700_002_100);
        assert!(
            record_snapshot_for_account(
                &pk_hex,
                &next_encrypted,
                SnapshotSource::OutboundPublish,
                None,
                1_700_002_101,
                false,
            )
            .is_none()
        );

        // Once decrypted private count shows a genuine mass drop (20 -> 3), alert fires.
        let real_drop = signed_mute_list(&keys, 1, "ciphertext-v3", 1_700_002_200);
        let alert = record_snapshot_for_account(
            &pk_hex,
            &real_drop,
            SnapshotSource::InboundHydration,
            Some(2), // 1 public + 2 private = 3 total
            1_700_002_201,
            false,
        )
        .expect("expected genuine private mute drop alert");
        assert_eq!(alert.base_count, 20);
        assert_eq!(alert.new_count, 3);
    }

    #[test]
    fn restore_builder_bumps_timestamp_monotonically_above_newest_seen() {
        let keys = Keys::generate();
        let original = signed_contact_list(&keys, 15, 1_700_003_000);
        let snap = ListSnapshot {
            event_id: original.id.to_hex(),
            pubkey: keys.public_key().to_hex(),
            kind: 3,
            d_tag: None,
            created_at: 1_700_003_000,
            item_count: 15,
            count_complete: true,
            source: SnapshotSource::InboundHydration,
            saved_at: 1_700_003_001,
            event_json: serde_json::to_string(&original).unwrap(),
        };

        // Even if wall-clock `now_secs` lags behind `newest_seen_ts`, restore strictly beats it.
        let builder = build_restore_event_builder(&snap, 1_700_009_999, 1_700_005_000)
            .expect("restore builder");
        let restored = builder.finalize(&keys).expect("sign restored");
        assert_eq!(restored.created_at.as_secs(), 1_700_010_000);
        assert_eq!(restored.kind, Kind::ContactList);
        assert_eq!(restored.tags.len(), 15);
    }

    #[test]
    fn snapshots_and_alerts_are_strictly_pubkey_scoped() {
        let keys_a = Keys::generate();
        let keys_b = Keys::generate();
        let pk_a = keys_a.public_key().to_hex();
        let pk_b = keys_b.public_key().to_hex();

        let ev_a = signed_contact_list(&keys_a, 14, 1_700_004_000);
        // Submitting A's event under B's account must be ignored.
        assert!(
            record_snapshot_for_account(
                &pk_b,
                &ev_a,
                SnapshotSource::InboundHydration,
                None,
                1_700_004_001,
                false,
            )
            .is_none()
        );
        assert!(read_in_memory_snapshots(&pk_b, 3).is_empty());

        // Recording under A stores strictly under A and not B.
        assert!(
            record_snapshot_for_account(
                &pk_a,
                &ev_a,
                SnapshotSource::InboundHydration,
                None,
                1_700_004_001,
                false,
            )
            .is_none()
        );
        assert_eq!(read_in_memory_snapshots(&pk_a, 3).len(), 1);
        assert!(read_in_memory_snapshots(&pk_b, 3).is_empty());
    }
}
