use nostrblue_protocol::messaging_types::{
    ChatFeedType, ChatNotificationMode, Nip29InboxMode, default_enabled_chat_feeds,
};
use nostrblue_protocol::CompactSortExt;
use super::*;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::auth_store;
use dioxus::signals::ReadableExt;
use nostr::prelude::{EventId, PublicKey, Timestamp, UnsignedEvent};
use std::collections::HashMap;

/// Maximum number of per-room `last_read` timestamps persisted inside the
/// encrypted NIP-78 `UserPrefsBlob` (keeps relay `max_content_length` flat).
pub const MAX_SYNCED_DM_READ_ROOMS: usize = 250;

/// Minimum quiet interval (seconds) between automatic remote `UserPrefsBlob`
/// syncs triggered solely by `last_read` cursor advances on local-key signers.
const LOCAL_SIGNER_READ_SYNC_INTERVAL_SECS: u64 = 60;

/// Persisted DM preferences embedded inside encrypted NIP-78 `UserPrefsBlob`
/// (`nostr.blue/prefs`) and mirrored locally per signed-in account.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DmPrefsData {
    /// Per-room last-read unix seconds (capped to the 250 most-recently-read
    /// rooms when snapshotted for remote sync; merged monotonically via `max`).
    #[serde(default)]
    pub last_read: HashMap<String, u64>,
    /// Canonical conversation keys (or `mls:<group_id>`) pinned to top.
    #[serde(default)]
    pub pinned_rooms: Vec<String>,
    /// Canonical conversation keys (or `mls:<group_id>`) muted for alerts/badges.
    #[serde(default)]
    pub muted_rooms: Vec<String>,
    /// Canonical conversation keys (or `mls:<group_id>`) filed under Archived.
    #[serde(default)]
    pub archived_rooms: Vec<String>,
    /// Non-followed conversation keys explicitly accepted from Requests → Known.
    #[serde(default)]
    pub accepted_requests: Vec<String>,
    /// Auto-decrypt NIP-17 encrypted media inside Known conversations
    /// (Message Requests always stay click-to-decrypt behind blurhash/thumbhash).
    #[serde(default = "default_auto_decrypt_known_media")]
    pub auto_decrypt_known_media: bool,
    /// Protocols shown in the unified `/dms` inbox and watched in the background.
    /// Defaults to `[Nip17, Nip04]` (Marmot MLS, NIP-29, and NIP-28 opt-in).
    #[serde(default = "default_enabled_chat_feeds")]
    pub enabled_chat_feeds: Vec<ChatFeedType>,
    /// True once the user has explicitly opted in or out of Marmot MLS (on
    /// `/welcome`, `/marmot`, or `/settings/messages`). Legacy blobs lacking
    /// this flag never silently auto-enable Marmot on a fresh device without a
    /// local vault (`P0-9`).
    #[serde(default)]
    pub marmot_opt_in_configured: bool,
    /// Layout for opt-in NIP-29 relay groups inside `/dms`.
    #[serde(default)]
    pub nip29_inbox_mode: Nip29InboxMode,
    /// Default disappearing-message retention timer (seconds; `0` = Off) pre-filled
    /// when creating a new Marmot encrypted chat or group.
    #[serde(default)]
    pub marmot_default_disappearing_secs: u64,
    /// Whether external URL link previews are fetched inside Marmot chats
    /// (privacy-safe default: `false`).
    #[serde(default)]
    pub marmot_link_previews_enabled: bool,
    /// Per-room notification mode (`All` / `MentionsOnly` / `Muted`) keyed by
    /// canonical lowercase room key. Supersedes coarse `muted_rooms` while
    /// keeping `muted_rooms` synchronized for backward compatibility.
    #[serde(default)]
    pub room_notification_modes: HashMap<String, ChatNotificationMode>,
}

fn default_auto_decrypt_known_media() -> bool {
    true
}

impl Default for DmPrefsData {
    fn default() -> Self {
        Self {
            last_read: HashMap::new(),
            pinned_rooms: Vec::new(),
            muted_rooms: Vec::new(),
            archived_rooms: Vec::new(),
            accepted_requests: Vec::new(),
            auto_decrypt_known_media: true,
            enabled_chat_feeds: default_enabled_chat_feeds(),
            marmot_opt_in_configured: false,
            nip29_inbox_mode: Nip29InboxMode::Inline,
            marmot_default_disappearing_secs: 0,
            marmot_link_previews_enabled: false,
            room_notification_modes: HashMap::new(),
        }
    }
}

impl DmPrefsData {
    /// Cap a `last_read` map to the `MAX_SYNCED_DM_READ_ROOMS` most-recently-read
    /// entries so NIP-78 blobs stay bounded.
    pub fn cap_last_read(map: &HashMap<String, u64>) -> HashMap<String, u64> {
        if map.len() <= MAX_SYNCED_DM_READ_ROOMS {
            return map.clone();
        }
        let mut pairs: Vec<(&String, &u64)> = map.iter().collect();
        pairs.sort_compact_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        pairs
            .into_iter()
            .take(MAX_SYNCED_DM_READ_ROOMS)
            .map(|(k, &v)| (k.clone(), v))
            .collect()
    }

    /// Monotonic merge of `local` and `remote` DM preferences:
    /// - `last_read` takes per-key `max(local, remote)` and caps to 250 newest.
    /// - `remote` governs explicit list toggles (`pinned`, `muted`, `archived`,
    ///   `accepted_requests`, `auto_decrypt_known_media`), while empty remote
    ///   lists preserve local entries only when remote had none of its own.
    pub fn merge(local: &Self, remote: &Self) -> Self {
        let mut combined_read = local.last_read.clone();
        for (k, &v) in &remote.last_read {
            let entry = combined_read.entry(k.clone()).or_insert(0);
            if v > *entry {
                *entry = v;
            }
        }
        Self {
            last_read: Self::cap_last_read(&combined_read),
            pinned_rooms: remote.pinned_rooms.clone(),
            muted_rooms: remote.muted_rooms.clone(),
            archived_rooms: remote.archived_rooms.clone(),
            accepted_requests: remote.accepted_requests.clone(),
            auto_decrypt_known_media: remote.auto_decrypt_known_media,
            enabled_chat_feeds: remote.enabled_chat_feeds.clone(),
            marmot_opt_in_configured: remote.marmot_opt_in_configured || local.marmot_opt_in_configured,
            nip29_inbox_mode: remote.nip29_inbox_mode,
            marmot_default_disappearing_secs: remote.marmot_default_disappearing_secs,
            marmot_link_previews_enabled: remote.marmot_link_previews_enabled,
            room_notification_modes: remote.room_notification_modes.clone(),
        }
    }
}

/// O(1) per-conversation and per-MLS-group last-read timestamps (unix seconds),
/// persisted locally to `platform::storage` and coarsely synced via `UserPrefsBlob`.
pub static DM_LAST_READ: GlobalEntityStore<String, u64> = Global::new(|| EntityMap::new(1024));

/// O(1) per-conversation unsent draft text (survives thread switches, cleared on logout).
pub static DM_DRAFTS: GlobalEntityStore<String, String> = Global::new(|| EntityMap::new(256));

/// Monotonic revision bumped whenever `DM_LAST_READ` or `DM_DRAFTS` changes so
/// the unified inbox projector updates affected rows cleanly.
pub static DM_UI_STATE_REVISION: GlobalSignal<u64> = Signal::global(|| 0);

fn bump_dm_ui_state_revision() {
    if dioxus::core::Runtime::try_current().is_some() {
        DM_UI_STATE_REVISION.with_mut(|rev| *rev = rev.wrapping_add(1));
    }
}

/// Reactive DM room organization preferences (pinned, muted, archived, accepted, media).
pub static DM_PREFS: GlobalSignal<DmPrefsData> = Signal::global(DmPrefsData::default);

/// Timestamp of the last coarse remote `last_read` sync (non-reactive throttle).
static LAST_REMOTE_READ_SYNC_SECS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Currently active DM conversation key (when `/dms` has a thread open),
/// so background live delivery marks incoming messages read immediately
/// instead of incrementing unread badges or firing OS notifications.
pub static ACTIVE_DM_CONVERSATION: GlobalSignal<Option<String>> = Signal::global(|| None);

/// Pre-select a DM partner pubkey so navigating to `Route::DMs {}` opens
/// directly into that conversation thread.
#[cfg_attr(not(feature = "marketplace"), allow(dead_code))]
pub fn open_conversation_with(pubkey: String) {
    *ACTIVE_DM_CONVERSATION.write() = Some(pubkey);
}

/// Delivery state of an outgoing NIP-17 DM rumor sent during this session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DmDeliveryStatus {
    Sending,
    Sent { relay_count: usize },
    Partial { ok: usize, total: usize },
    Failed(String),
}

/// Outgoing delivery metadata keyed by rumor `EventId` for delivery ticks,
/// relay inspection modals, and 1-tap retry without losing message text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmDeliveryRecord {
    pub status: DmDeliveryStatus,
    pub relays: Vec<String>,
    pub conversation_key: String,
    pub content: String,
    pub reply_to: Option<EventId>,
    pub subject: Option<String>,
    pub expiration_secs: Option<u64>,
    /// Preserved original rumor (including kind-15 encrypted media tags & URL)
    /// so `retry_dm` re-sends the exact rumor rather than downgrading media to text.
    pub rumor: Option<UnsignedEvent>,
    /// Number of distinct recipient gift wraps expected (`0` for note-to-self).
    pub expected_recipient_wraps: usize,
    /// Outer gift-wrap `event_id` hexes belonging to the CURRENT send/retry
    /// attempt for recipients. Stale callbacks from superseded attempts are
    /// ignored so `retry_dm` cannot be polluted by an old wrap's failure/OK.
    pub expected_wrap_ids: std::collections::HashSet<String>,
    /// Outer gift-wrap `event_id` hex for the sender's self-copy in the current attempt.
    pub expected_self_wrap_id: Option<String>,
    /// Per-wrap relay delivery outcomes keyed by outer gift-wrap `event_id` hex
    /// (`true` = accepted by >= 1 target relay, `false` = terminal failure).
    pub recipient_wrap_outcomes: HashMap<String, bool>,
    /// Outcome of the sender's own self-copy wrap (used for note-to-self DMs).
    pub self_wrap_succeeded: Option<bool>,
    /// Unique relay URLs that actually confirmed `OK` for this rumor's wraps.
    pub accepted_relays: Vec<String>,
}

/// Per-recipient NIP-17 delivery state shown in `DmDeliveryModal`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecipientDeliveryStatus {
    Sending,
    Delivered,
    NoInboxRelays,
    Failed(String),
}

/// Per-recipient delivery breakdown for a single outgoing NIP-17 rumor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecipientDeliveryInfo {
    pub pubkey_hex: String,
    pub status: RecipientDeliveryStatus,
    pub relays: Vec<String>,
    pub wrap_event_id: Option<String>,
}

static DM_RECIPIENT_DELIVERY: std::sync::LazyLock<
    std::sync::Mutex<lru::LruCache<EventId, Vec<RecipientDeliveryInfo>>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(lru::LruCache::new(
        std::num::NonZeroUsize::new(1024).expect("non-zero recipient delivery cache"),
    ))
});

pub(super) fn set_recipient_delivery_snapshot(
    rumor_id: EventId,
    entries: Vec<RecipientDeliveryInfo>,
) {
    let mut cache = DM_RECIPIENT_DELIVERY
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache.put(rumor_id, entries);
}

pub(super) fn bind_recipient_wrap_id(
    rumor_id: EventId,
    recipient_hex: &str,
    wrap_event_id: String,
) {
    let mut cache = DM_RECIPIENT_DELIVERY
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(entries) = cache.get_mut(&rumor_id)
        && let Some(entry) = entries
            .iter_mut()
            .find(|e| e.pubkey_hex.eq_ignore_ascii_case(recipient_hex))
    {
        entry.wrap_event_id = Some(wrap_event_id);
    }
}

pub(super) fn mark_recipient_local_failure(
    rumor_id: EventId,
    recipient_hex: &str,
    error: String,
) {
    let mut cache = DM_RECIPIENT_DELIVERY
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(entries) = cache.get_mut(&rumor_id)
        && let Some(entry) = entries
            .iter_mut()
            .find(|e| e.pubkey_hex.eq_ignore_ascii_case(recipient_hex))
    {
        entry.status = RecipientDeliveryStatus::Failed(error);
    }
}

pub(super) fn mark_recipient_wrap_outcome(
    rumor_id: EventId,
    wrap_event_id: &str,
    succeeded: bool,
    error: Option<&str>,
) {
    let mut cache = DM_RECIPIENT_DELIVERY
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(entries) = cache.get_mut(&rumor_id)
        && let Some(entry) = entries
            .iter_mut()
            .find(|e| e.wrap_event_id.as_deref() == Some(wrap_event_id))
    {
        entry.status = if succeeded {
            RecipientDeliveryStatus::Delivered
        } else {
            RecipientDeliveryStatus::Failed(
                error
                    .unwrap_or("Recipient inbox relays rejected the message")
                    .to_string(),
            )
        };
    }
}

/// Read the per-recipient delivery breakdown for an outgoing rumor `EventId`.
pub fn get_recipient_delivery_statuses(rumor_id: &EventId) -> Vec<RecipientDeliveryInfo> {
    let mut cache = DM_RECIPIENT_DELIVERY
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache.get(rumor_id).cloned().unwrap_or_default()
}

pub(super) fn clear_recipient_delivery_cache() {
    DM_RECIPIENT_DELIVERY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Session-local outgoing DM delivery tracking keyed by rumor `EventId`.
pub static DM_DELIVERY_STATUS: crate::stores::entity_store::GlobalEntityStore<EventId, DmDeliveryRecord> =
    Global::new(|| crate::stores::entity_store::EntityMap::new(1024));

/// Recompute aggregate [`DmDeliveryStatus`] from recorded wrap outcomes.
///
/// Used both by live relay callbacks (`record_wrap_delivery_outcome`) and by
/// post-loop local failure accounting (`apply_local_delivery_failures`) so a
/// multi-recipient DM never sticks in `Sending` if a later recipient fails
/// local wrap creation or enqueue after earlier wraps have already resolved.
pub(super) fn recompute_delivery_status(
    rec: &DmDeliveryRecord,
    fallback_error: Option<String>,
) -> DmDeliveryStatus {
    if rec.expected_recipient_wraps == 0 {
        match rec.self_wrap_succeeded {
            Some(true) => DmDeliveryStatus::Sent {
                relay_count: rec.accepted_relays.len().max(1),
            },
            Some(false) => DmDeliveryStatus::Failed(
                fallback_error
                    .unwrap_or_else(|| "Failed to deliver message to your inbox relays".to_string()),
            ),
            None => DmDeliveryStatus::Sending,
        }
    } else {
        let resolved = rec.recipient_wrap_outcomes.len();
        let ok = rec.recipient_wrap_outcomes.values().filter(|&&v| v).count();
        if resolved < rec.expected_recipient_wraps {
            DmDeliveryStatus::Sending
        } else if ok == rec.expected_recipient_wraps {
            DmDeliveryStatus::Sent {
                relay_count: rec.accepted_relays.len().max(1),
            }
        } else if ok > 0 {
            DmDeliveryStatus::Partial {
                ok,
                total: rec.expected_recipient_wraps,
            }
        } else {
            DmDeliveryStatus::Failed(
                fallback_error
                    .unwrap_or_else(|| "Recipient inbox relays rejected the message".to_string()),
            )
        }
    }
}

/// Record local wrap/enqueue failures after the delivery loop completes and
/// recompute aggregate status so earlier resolved wraps transition cleanly to
/// `Partial` or `Failed` instead of sticking in `Sending`.
pub(super) fn apply_local_delivery_failures(
    rumor_id: EventId,
    local_failed_recipients: Vec<String>,
    self_wrap_failed_locally: bool,
    fallback_error: Option<String>,
) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = DM_DELIVERY_STATUS.resolve();
    let Some(mut rec) = store.peek_entry(&rumor_id) else {
        return;
    };
    for key in local_failed_recipients {
        rec.recipient_wrap_outcomes.insert(key, false);
    }
    if rec.expected_recipient_wraps == 0 && self_wrap_failed_locally {
        rec.self_wrap_succeeded = Some(false);
    }
    rec.status = recompute_delivery_status(&rec, fallback_error);
    store.insert_entry(rumor_id, rec);
}

/// Update outgoing [`DM_DELIVERY_STATUS`] from a real `publish_queue` relay
/// outcome for a single NIP-17 gift wrap (`A6`).
///
/// Self-copy wraps alone never flip a 1:1 or group DM to `Sent` — `Sent` is
/// reported only once every expected recipient wrap has been accepted by at
/// least one target inbox relay.
pub fn record_wrap_delivery_outcome(
    rumor_id: EventId,
    wrap_event_id: String,
    is_recipient_wrap: bool,
    succeeded: bool,
    accepted_relays: Vec<String>,
    error: Option<String>,
    session_gen: u64,
) {
    if !auth_store::session_current(session_gen)
        || dioxus::core::Runtime::try_current().is_none()
    {
        return;
    }
    let store = DM_DELIVERY_STATUS.resolve();
    let Some(mut rec) = store.peek_entry(&rumor_id) else {
        return;
    };
    if is_recipient_wrap {
        if !rec.expected_wrap_ids.is_empty() && !rec.expected_wrap_ids.contains(&wrap_event_id) {
            return;
        }
    } else if rec
        .expected_self_wrap_id
        .as_deref()
        .is_some_and(|expected| expected != wrap_event_id)
    {
        return;
    }
    for url in accepted_relays {
        if !rec.accepted_relays.contains(&url) {
            rec.accepted_relays.push(url);
        }
    }
    if is_recipient_wrap {
        mark_recipient_wrap_outcome(rumor_id, &wrap_event_id, succeeded, error.as_deref());
        rec.recipient_wrap_outcomes.insert(wrap_event_id, succeeded);
    } else {
        rec.self_wrap_succeeded = Some(succeeded);
    }
    rec.status = recompute_delivery_status(&rec, error);
    store.insert_entry(rumor_id, rec);
}

pub(super) fn read_state_storage_key(pubkey_hex: &str) -> String {
    format!("nb_dm_last_read_v1:{}", pubkey_hex.to_ascii_lowercase())
}

pub(super) fn dm_prefs_storage_key(pubkey_hex: &str) -> String {
    format!("nb_dm_prefs_v1:{}", pubkey_hex.to_ascii_lowercase())
}

pub fn mls_read_key(mls_group_id_hex: &str) -> String {
    format!("mls:{}", mls_group_id_hex.trim().to_ascii_lowercase())
}

pub(super) fn persist_read_state(map: &HashMap<String, u64>) {
    if let Some(pk) = auth_store::get_pubkey() {
        let _ = crate::platform::storage::set(&read_state_storage_key(&pk), map);
    }
}

fn persist_dm_prefs_local(prefs: &DmPrefsData) {
    if let Some(pk) = auth_store::get_pubkey() {
        let _ = crate::platform::storage::set(&dm_prefs_storage_key(&pk), prefs);
    }
}

/// True only when the unified NIP-78 preference blob has authoritatively loaded
/// from relays (preventing boot-time DM interactions from overwriting remote prefs).
fn prefs_blob_loaded() -> bool {
    matches!(
        *crate::stores::user_prefs::USER_PREFS_STATE.peek(),
        crate::stores::ui::sidebar_store::Nip78LoadState::Loaded
    )
}

fn enqueue_dm_prefs_remote_if_safe() {
    crate::stores::user_prefs::blob::cache_main_prefs_snapshot();
    if auth_store::is_authenticated() && prefs_blob_loaded() {
        crate::platform::spawn::spawn_forever_catch_unwind("dm_prefs_remote_sync", async {
            crate::stores::user_prefs::sidecar::enqueue_main_from_signals().await;
        });
    }
}

/// Coarsely sync `last_read` to `UserPrefsBlob`:
/// - Always persists locally immediately (caller already called `persist_read_state`).
/// - Remote NIP-78 enqueue only fires when `USER_PREFS_STATE` is `Loaded`, AND
///   either `force_sync` is true (`Mark all read`) or the active signer is local
///   and at least `LOCAL_SIGNER_READ_SYNC_INTERVAL_SECS` have elapsed (never
///   hammering NIP-07/46/55 remote signers on every thread click).
pub(super) fn maybe_sync_read_state_remote(force_sync: bool) {
    if !auth_store::is_authenticated() || !prefs_blob_loaded() {
        return;
    }
    let now = crate::platform::timestamp::now_secs();
    if !force_sync {
        if !crate::stores::signer::is_active_signer_local() {
            return;
        }
        let prev = LAST_REMOTE_READ_SYNC_SECS.load(std::sync::atomic::Ordering::Relaxed);
        if now.saturating_sub(prev) < LOCAL_SIGNER_READ_SYNC_INTERVAL_SECS {
            return;
        }
    }
    LAST_REMOTE_READ_SYNC_SECS.store(now, std::sync::atomic::Ordering::Relaxed);
    enqueue_dm_prefs_remote_if_safe();
}

/// Snapshot current DM preferences + 250-room-capped `last_read` for `UserPrefsBlob`.
pub fn snapshot_dm_prefs() -> Option<DmPrefsData> {
    let mut prefs = DM_PREFS.peek().clone();
    let read_map = DM_LAST_READ.resolve().snapshot_entries();
    prefs.last_read = DmPrefsData::cap_last_read(&read_map);
    let is_default = prefs.last_read.is_empty()
        && prefs.pinned_rooms.is_empty()
        && prefs.muted_rooms.is_empty()
        && prefs.archived_rooms.is_empty()
        && prefs.accepted_requests.is_empty()
        && prefs.auto_decrypt_known_media
        && prefs.enabled_chat_feeds == default_enabled_chat_feeds()
        && !prefs.marmot_opt_in_configured
        && prefs.nip29_inbox_mode == Nip29InboxMode::Inline
        && prefs.marmot_default_disappearing_secs == 0
        && !prefs.marmot_link_previews_enabled
        && prefs.room_notification_modes.is_empty();
    if is_default {
        None
    } else {
        Some(prefs)
    }
}

fn sync_marmot_opted_in_signal(prefs: &DmPrefsData) {
    if dioxus::core::Runtime::try_current().is_some() {
        let on = prefs.enabled_chat_feeds.contains(&ChatFeedType::Marmot);
        if *nostrblue_core::lifecycle::MARMOT_OPTED_IN.peek() != on {
            *nostrblue_core::lifecycle::MARMOT_OPTED_IN.write() = on;
        }
    }
}

/// Normalize legacy `DmPrefsData` snapshots saved when Marmot was default-ON:
/// if the user never explicitly configured Marmot (`!marmot_opt_in_configured`),
/// keep `ChatFeedType::Marmot` enabled automatically ONLY when this device
/// already holds an initialized local Marmot vault (zero new signing prompts).
fn apply_legacy_marmot_opt_in_guard(prefs: &mut DmPrefsData, pubkey_hex: Option<&str>) {
    if !prefs.marmot_opt_in_configured
        && prefs.enabled_chat_feeds.contains(&ChatFeedType::Marmot)
    {
        let has_local_vault = pubkey_hex
            .map(crate::stores::social::marmot_store::has_local_marmot_vault_sync)
            .unwrap_or(false);
        if !has_local_vault {
            prefs.enabled_chat_feeds.retain(|f| *f != ChatFeedType::Marmot);
        }
    }
}

/// Apply synced `DmPrefsData` from `UserPrefsBlob`, merging `last_read`
/// monotonically (`max(local, remote)`) and recomputing conversation unreads.
pub fn apply_dm_prefs(remote: &DmPrefsData) {
    let store = DM_LAST_READ.resolve();
    let mut merged_read = store.snapshot_entries();
    let mut read_changed = false;
    for (k, &remote_ts) in &remote.last_read {
        let local_ts = merged_read.get(k).copied().unwrap_or(0);
        if remote_ts > local_ts {
            store.insert_entry(k.clone(), remote_ts);
            merged_read.insert(k.clone(), remote_ts);
            read_changed = true;
        }
    }
    if read_changed {
        persist_read_state(&merged_read);
        bump_dm_ui_state_revision();
    }

    let active_pk = auth_store::get_pubkey();
    let mut next_prefs = remote.clone();
    next_prefs.last_read = DmPrefsData::cap_last_read(&merged_read);
    apply_legacy_marmot_opt_in_guard(&mut next_prefs, active_pk.as_deref());
    *DM_PREFS.write() = next_prefs.clone();
    sync_marmot_opted_in_signal(&next_prefs);
    persist_dm_prefs_local(&next_prefs);

    if let Some(pk) = active_pk {
        recompute_all_conversation_unreads(&pk.to_ascii_lowercase(), &merged_read);
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct StoredDmDraft {
    text: String,
    saved_at: u64,
}

impl nostrblue_core::stores::content::local_draft_store::Draft for StoredDmDraft {
    fn saved_at(&self) -> u64 {
        self.saved_at
    }
}

const LOCAL_DM_DRAFT_STORE: nostrblue_core::stores::content::local_draft_store::LocalDraftStore<
    StoredDmDraft,
> = nostrblue_core::stores::content::local_draft_store::LocalDraftStore::new("dm_draft_v1");

fn hydrate_local_dm_draft_if_present(room_key: &str) -> String {
    let Some(pk) = auth_store::get_pubkey().map(|p| p.to_ascii_lowercase()) else {
        return String::new();
    };
    if let Some(stored) = LOCAL_DM_DRAFT_STORE.read(&[&pk, room_key])
        && !stored.text.trim().is_empty()
    {
        DM_DRAFTS
            .resolve()
            .insert_entry(room_key.to_string(), stored.text.clone());
        return stored.text;
    }
    String::new()
}

pub fn get_dm_draft_peek(room_key: &str) -> String {
    if let Some(existing) = DM_DRAFTS.resolve().peek_entry(room_key) {
        return existing;
    }
    hydrate_local_dm_draft_if_present(room_key)
}

pub fn get_dm_draft_tracked(room_key: &str) -> String {
    if let Some(existing) = DM_DRAFTS.resolve().get_tracked(room_key) {
        return existing;
    }
    hydrate_local_dm_draft_if_present(room_key)
}

pub fn set_dm_draft(room_key: &str, text: String) {
    let store = DM_DRAFTS.resolve();
    let was_empty = store
        .peek_entry(room_key)
        .is_none_or(|existing| existing.trim().is_empty());
    let is_empty = text.trim().is_empty();
    let owner_pk = auth_store::get_pubkey().map(|p| p.to_ascii_lowercase());
    if is_empty {
        if !was_empty {
            store.remove_entry(room_key);
        }
        if let Some(ref pk) = owner_pk {
            LOCAL_DM_DRAFT_STORE.clear(&[pk.as_str(), room_key]);
        }
    } else {
        if let Some(ref pk) = owner_pk {
            LOCAL_DM_DRAFT_STORE.save(
                &[pk.as_str(), room_key],
                &StoredDmDraft {
                    text: text.clone(),
                    saved_at: crate::platform::timestamp::now_secs(),
                },
            );
        }
        store.insert_entry(room_key.to_string(), text);
    }
    // Only notify the unified inbox projector when the room's `has_draft` badge
    // transitions between empty and non-empty (zero inbox rebuilds per keystroke!).
    if was_empty != is_empty {
        bump_dm_ui_state_revision();
    }
}

/// NIP-37 logical `d`-tag prefix for encrypted DM drafts (`dm:<partner_or_group_id>`).
/// `draft_store::save_generic_draft(14, ...)` namespaces this as `14:dm:<id>`.
pub const NIP37_DM_DRAFT_PREFIX: &str = "dm:";

#[derive(Default)]
struct CloudDmDraftsState {
    hydrated_owner: Option<String>,
    hydrating: bool,
    synced_keys: std::collections::HashSet<String>,
}

static CLOUD_DM_DRAFTS_STATE: std::sync::LazyLock<std::sync::Mutex<CloudDmDraftsState>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(CloudDmDraftsState::default()));

pub(super) fn clear_cloud_dm_drafts_state() {
    let mut st = CLOUD_DM_DRAFTS_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    st.hydrated_owner = None;
    st.hydrating = false;
    st.synced_keys.clear();
}

/// Canonical NIP-37 draft identifier for a DM conversation (`dm:<partner_or_group_id>`).
pub fn nip37_dm_draft_identifier(conversation_key: &str) -> String {
    let normalized = conversation_key.trim().to_ascii_lowercase();
    if normalized.starts_with(NIP37_DM_DRAFT_PREFIX) {
        normalized
    } else {
        format!("{NIP37_DM_DRAFT_PREFIX}{normalized}")
    }
}

/// Recover the canonical conversation key from a NIP-37 DM draft identifier.
pub fn parse_nip37_dm_draft_identifier(identifier: &str) -> Option<String> {
    let rest = identifier.trim().strip_prefix(NIP37_DM_DRAFT_PREFIX)?.trim();
    if rest.is_empty() {
        None
    } else {
        Some(rest.to_ascii_lowercase())
    }
}

/// Build the unsigned NIP-17 kind-14 event JSON encrypted inside a NIP-37
/// kind-31234 DM draft wrap.
pub fn build_dm_draft_payload_json(
    sender_pubkey_hex: &str,
    conversation_key: &str,
    content: &str,
    reply_to: Option<EventId>,
    subject: Option<&str>,
) -> Result<String, String> {
    let now = crate::platform::timestamp::now_secs();
    let mut tags: Vec<Vec<String>> = conversation_key
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|p| vec!["p".to_string(), p.to_ascii_lowercase()])
        .collect();
    if let Some(reply_id) = reply_to {
        tags.push(vec!["e".to_string(), reply_id.to_hex()]);
    }
    if let Some(subj) = subject.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(vec!["subject".to_string(), subj.to_string()]);
    }
    let payload = serde_json::json!({
        "kind": nostr::event::Kind::PrivateDirectMessage.as_u16(),
        "pubkey": sender_pubkey_hex,
        "created_at": now,
        "content": content,
        "tags": tags,
    });
    serde_json::to_string(&payload).map_err(|e| format!("Failed to serialize DM draft: {e}"))
}

/// Parse decrypted NIP-37 unsigned kind-14 DM draft JSON back into draft text.
pub fn parse_dm_draft_payload_json(json: &str) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("Failed to parse DM draft JSON: {e}"))?;
    if let Some(kind) = value.get("kind").and_then(|v| v.as_u64())
        && kind != u64::from(nostr::event::Kind::PrivateDirectMessage.as_u16())
    {
        return Err(format!("Unexpected DM draft kind: {kind}"));
    }
    Ok(value
        .get("content")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string())
}

/// Whether a conversation currently has a tracked NIP-37 encrypted cloud draft.
pub fn has_synced_cloud_dm_draft(conversation_key: &str) -> bool {
    let key = conversation_key.trim().to_ascii_lowercase();
    CLOUD_DM_DRAFTS_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .synced_keys
        .contains(&key)
}

/// Hydrate encrypted NIP-37 (`kind 31234`, `k=14`) DM drafts once per signed-in
/// session into `DM_DRAFTS` without overwriting any non-empty local draft text.
pub async fn hydrate_cloud_dm_drafts_once() -> Result<usize, String> {
    if !*crate::stores::nostr_client::HAS_SIGNER.peek() {
        return Ok(0);
    }
    let owner = crate::stores::nostr_client::get_cached_pubkey()?
        .to_hex()
        .to_ascii_lowercase();
    {
        let mut st = CLOUD_DM_DRAFTS_STATE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if st.hydrating || st.hydrated_owner.as_deref() == Some(owner.as_str()) {
            return Ok(0);
        }
        st.hydrating = true;
    }
    let session_gen = auth_store::session_generation();
    let res = crate::stores::draft_store::load_generic_drafts(
        nostr::event::Kind::PrivateDirectMessage.as_u16(),
    )
    .await;
    if !auth_store::session_current(session_gen) {
        let mut st = CLOUD_DM_DRAFTS_STATE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        st.hydrating = false;
        return Ok(0);
    }
    match res {
        Ok(raw) => {
            let mut hydrated_count = 0usize;
            let mut synced_keys = Vec::new();
            for (identifier, decrypted_json, _ts) in raw {
                let Some(convo_key) = parse_nip37_dm_draft_identifier(&identifier) else {
                    continue;
                };
                match parse_dm_draft_payload_json(&decrypted_json) {
                    Ok(text) => {
                        synced_keys.push(convo_key.clone());
                        if !text.trim().is_empty()
                            && get_dm_draft_peek(&convo_key).trim().is_empty()
                        {
                            set_dm_draft(&convo_key, text);
                            hydrated_count += 1;
                        }
                    }
                    Err(e) => {
                        log::debug!("Skipping unreadable NIP-37 DM draft {identifier}: {e}");
                    }
                }
            }
            let mut st = CLOUD_DM_DRAFTS_STATE
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            st.hydrating = false;
            st.hydrated_owner = Some(owner);
            for k in synced_keys {
                st.synced_keys.insert(k);
            }
            Ok(hydrated_count)
        }
        Err(e) => {
            let mut st = CLOUD_DM_DRAFTS_STATE
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            st.hydrating = false;
            Err(e)
        }
    }
}

/// Save a debounced encrypted NIP-37 (`kind 31234`, `k=14`, `d=14:dm:<key>`) DM draft.
pub async fn save_cloud_dm_draft(
    conversation_key: &str,
    content: &str,
    reply_to: Option<EventId>,
    subject: Option<&str>,
) -> Result<(), String> {
    if content.trim().is_empty() {
        return Ok(());
    }
    let sender_hex = crate::stores::nostr_client::get_cached_pubkey()?.to_hex();
    let payload_json =
        build_dm_draft_payload_json(&sender_hex, conversation_key, content, reply_to, subject)?;
    let identifier = nip37_dm_draft_identifier(conversation_key);
    crate::stores::draft_store::save_generic_draft(
        nostr::event::Kind::PrivateDirectMessage.as_u16(),
        &identifier,
        &payload_json,
    )
    .await?;
    CLOUD_DM_DRAFTS_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .synced_keys
        .insert(conversation_key.trim().to_ascii_lowercase());
    Ok(())
}

/// Delete (tombstone) a previously saved NIP-37 encrypted DM draft on send or clear.
pub async fn delete_cloud_dm_draft(conversation_key: &str) -> Result<(), String> {
    let identifier = nip37_dm_draft_identifier(conversation_key);
    let res = crate::stores::draft_store::delete_generic_draft(
        nostr::event::Kind::PrivateDirectMessage.as_u16(),
        &identifier,
    )
    .await;
    if res.is_ok() {
        CLOUD_DM_DRAFTS_STATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .synced_keys
            .remove(&conversation_key.trim().to_ascii_lowercase());
    }
    res
}

fn lookup_notification_mode(prefs: &DmPrefsData, room_key: &str) -> ChatNotificationMode {
    if let Some((_, &mode)) = prefs
        .room_notification_modes
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(room_key))
    {
        return mode;
    }
    if prefs
        .muted_rooms
        .iter()
        .any(|k| k.eq_ignore_ascii_case(room_key))
    {
        return ChatNotificationMode::Muted;
    }
    ChatNotificationMode::All
}

pub fn room_notification_mode(room_key: &str) -> ChatNotificationMode {
    lookup_notification_mode(&DM_PREFS.read(), room_key)
}

pub fn room_notification_mode_peek(room_key: &str) -> ChatNotificationMode {
    lookup_notification_mode(&DM_PREFS.peek(), room_key)
}

pub fn set_room_notification_mode(room_key: &str, mode: ChatNotificationMode) {
    set_room_notification_mode_inner(room_key, mode, true);
}

pub fn set_room_notification_mode_from_small_state(room_key: &str, mode: ChatNotificationMode) {
    set_room_notification_mode_inner(room_key, mode, false);
}

fn set_room_notification_mode_inner(
    room_key: &str,
    mode: ChatNotificationMode,
    emit_small_state: bool,
) {
    let key_lower = room_key.to_ascii_lowercase();
    mutate_dm_prefs(|p| {
        p.room_notification_modes
            .retain(|k, _| !k.eq_ignore_ascii_case(&key_lower));
        if mode != ChatNotificationMode::All {
            p.room_notification_modes.insert(key_lower.clone(), mode);
        }
        if mode == ChatNotificationMode::Muted {
            if !p.muted_rooms.iter().any(|k| k.eq_ignore_ascii_case(&key_lower)) {
                p.muted_rooms.push(key_lower.clone());
            }
        } else {
            p.muted_rooms.retain(|k| !k.eq_ignore_ascii_case(&key_lower));
        }
    });
    if emit_small_state && let Some(gid) = key_lower.strip_prefix("mls:") {
        crate::stores::social::marmot_store::record_small_state_local_change_bg(
            nostrblue_protocol::marmot_types::MarmotSmallStateLocalChange::Mute {
                mls_group_id_hex: gid.to_string(),
                muted: mode == ChatNotificationMode::Muted,
            },
        );
    }
}

pub fn is_feed_enabled(feed: ChatFeedType) -> bool {
    DM_PREFS.read().enabled_chat_feeds.contains(&feed)
}

pub fn is_feed_enabled_peek(feed: ChatFeedType) -> bool {
    DM_PREFS.peek().enabled_chat_feeds.contains(&feed)
}

pub fn set_feed_enabled(feed: ChatFeedType, enabled: bool) {
    mutate_dm_prefs(|p| {
        if feed == ChatFeedType::Marmot {
            p.marmot_opt_in_configured = true;
        }
        if enabled {
            if !p.enabled_chat_feeds.contains(&feed) {
                p.enabled_chat_feeds.push(feed);
            }
        } else {
            p.enabled_chat_feeds.retain(|f| *f != feed);
        }
    });
    if feed == ChatFeedType::Marmot && !enabled {
        crate::stores::social::marmot_store::set_marmot_readiness_state(
            nostrblue_core::lifecycle::MarmotReadinessState {
                checked: true,
                enabled: false,
                ..Default::default()
            },
        );
    }
}

#[allow(dead_code)]
pub fn nip29_inbox_mode() -> Nip29InboxMode {
    DM_PREFS.read().nip29_inbox_mode
}

#[allow(dead_code)]
pub fn nip29_inbox_mode_peek() -> Nip29InboxMode {
    DM_PREFS.peek().nip29_inbox_mode
}

pub fn set_nip29_inbox_mode(mode: Nip29InboxMode) {
    mutate_dm_prefs(|p| {
        p.nip29_inbox_mode = mode;
    });
}

pub fn marmot_default_disappearing_secs() -> u64 {
    DM_PREFS.read().marmot_default_disappearing_secs
}

#[allow(dead_code)]
pub fn marmot_default_disappearing_secs_peek() -> u64 {
    DM_PREFS.peek().marmot_default_disappearing_secs
}

pub fn set_marmot_default_disappearing_secs(secs: u64) {
    mutate_dm_prefs(|p| {
        p.marmot_default_disappearing_secs = secs;
    });
}

pub fn marmot_link_previews_enabled() -> bool {
    DM_PREFS.read().marmot_link_previews_enabled
}

#[allow(dead_code)]
pub fn marmot_link_previews_enabled_peek() -> bool {
    DM_PREFS.peek().marmot_link_previews_enabled
}

pub fn set_marmot_link_previews_enabled(enabled: bool) {
    mutate_dm_prefs(|p| {
        p.marmot_link_previews_enabled = enabled;
    });
}

pub fn is_room_pinned(room_key: &str) -> bool {
    DM_PREFS
        .read()
        .pinned_rooms
        .iter()
        .any(|k| k.eq_ignore_ascii_case(room_key))
}

pub fn is_room_muted(room_key: &str) -> bool {
    room_notification_mode(room_key) == ChatNotificationMode::Muted
}

pub fn is_room_muted_peek(room_key: &str) -> bool {
    room_notification_mode_peek(room_key) == ChatNotificationMode::Muted
}

pub fn is_room_archived(room_key: &str) -> bool {
    DM_PREFS
        .read()
        .archived_rooms
        .iter()
        .any(|k| k.eq_ignore_ascii_case(room_key))
}

pub fn is_room_archived_peek(room_key: &str) -> bool {
    DM_PREFS
        .peek()
        .archived_rooms
        .iter()
        .any(|k| k.eq_ignore_ascii_case(room_key))
}

pub fn is_request_accepted(room_key: &str) -> bool {
    DM_PREFS
        .read()
        .accepted_requests
        .iter()
        .any(|k| k.eq_ignore_ascii_case(room_key))
}

pub fn auto_decrypt_known_media_enabled() -> bool {
    DM_PREFS.read().auto_decrypt_known_media
}

fn mutate_dm_prefs(f: impl FnOnce(&mut DmPrefsData)) {
    let mut next = DM_PREFS.peek().clone();
    f(&mut next);
    *DM_PREFS.write() = next.clone();
    sync_marmot_opted_in_signal(&next);
    persist_dm_prefs_local(&next);
    enqueue_dm_prefs_remote_if_safe();
}

pub fn toggle_pin_room(room_key: &str) {
    let key = room_key.to_string();
    let mut next_pinned = false;
    mutate_dm_prefs(|p| {
        if let Some(pos) = p
            .pinned_rooms
            .iter()
            .position(|k| k.eq_ignore_ascii_case(&key))
        {
            p.pinned_rooms.remove(pos);
            next_pinned = false;
        } else {
            p.pinned_rooms.push(key.clone());
            p.archived_rooms.retain(|k| !k.eq_ignore_ascii_case(&key));
            next_pinned = true;
        }
    });
    if let Some(gid) = key.to_ascii_lowercase().strip_prefix("mls:") {
        crate::stores::social::marmot_store::record_small_state_local_change_bg(
            nostrblue_protocol::marmot_types::MarmotSmallStateLocalChange::Pin {
                mls_group_id_hex: gid.to_string(),
                pinned: next_pinned,
            },
        );
    }
}

/// Apply an incoming sibling `kind 475` pin decision without re-emitting.
pub fn set_room_pinned_from_small_state(room_key: &str, pinned: bool) {
    let key = room_key.to_ascii_lowercase();
    mutate_dm_prefs(|p| {
        if pinned {
            if !p.pinned_rooms.iter().any(|k| k.eq_ignore_ascii_case(&key)) {
                p.pinned_rooms.push(key.clone());
            }
            p.archived_rooms.retain(|k| !k.eq_ignore_ascii_case(&key));
        } else {
            p.pinned_rooms.retain(|k| !k.eq_ignore_ascii_case(&key));
        }
    });
}

pub fn toggle_mute_room(room_key: &str) {
    let next = if is_room_muted_peek(room_key) {
        ChatNotificationMode::All
    } else {
        ChatNotificationMode::Muted
    };
    set_room_notification_mode(room_key, next);
}

/// Idempotently mute AND archive a conversation in a single persisted update.
pub fn mute_and_archive_room(room_key: &str) {
    let key = room_key.to_ascii_lowercase();
    mutate_dm_prefs(|p| {
        if !p.muted_rooms.iter().any(|k| k.eq_ignore_ascii_case(&key)) {
            p.muted_rooms.push(key.clone());
        }
        p.room_notification_modes
            .retain(|k, _| !k.eq_ignore_ascii_case(&key));
        p.room_notification_modes
            .insert(key.clone(), ChatNotificationMode::Muted);
        if !p
            .archived_rooms
            .iter()
            .any(|k| k.eq_ignore_ascii_case(&key))
        {
            p.archived_rooms.push(key.clone());
        }
        p.pinned_rooms.retain(|k| !k.eq_ignore_ascii_case(&key));
    });
}

pub fn toggle_archive_room(room_key: &str) {
    let key = room_key.to_string();
    let mut next_archived = false;
    mutate_dm_prefs(|p| {
        if let Some(pos) = p
            .archived_rooms
            .iter()
            .position(|k| k.eq_ignore_ascii_case(&key))
        {
            p.archived_rooms.remove(pos);
            next_archived = false;
        } else {
            p.archived_rooms.push(key.clone());
            p.pinned_rooms.retain(|k| !k.eq_ignore_ascii_case(&key));
            next_archived = true;
        }
    });
    if let Some(gid) = key.to_ascii_lowercase().strip_prefix("mls:") {
        crate::stores::social::marmot_store::record_small_state_local_change_bg(
            nostrblue_protocol::marmot_types::MarmotSmallStateLocalChange::Archive {
                mls_group_id_hex: gid.to_string(),
                archived: next_archived,
            },
        );
    }
}

/// Idempotently archive or unarchive a room key (`dm:*`, `mls:*`, `nip29:*`).
pub fn set_room_archived(room_key: &str, archived: bool) {
    set_room_archived_inner(room_key, archived, true);
}

/// Apply an incoming sibling `kind 475` archive decision without re-emitting.
pub fn set_room_archived_from_small_state(room_key: &str, archived: bool) {
    set_room_archived_inner(room_key, archived, false);
}

fn set_room_archived_inner(room_key: &str, archived: bool, emit_small_state: bool) {
    let key = room_key.to_string();
    mutate_dm_prefs(|p| {
        if archived {
            if !p
                .archived_rooms
                .iter()
                .any(|k| k.eq_ignore_ascii_case(&key))
            {
                p.archived_rooms.push(key.clone());
            }
            p.pinned_rooms.retain(|k| !k.eq_ignore_ascii_case(&key));
        } else {
            p.archived_rooms.retain(|k| !k.eq_ignore_ascii_case(&key));
        }
    });
    if emit_small_state && let Some(gid) = key.to_ascii_lowercase().strip_prefix("mls:") {
        crate::stores::social::marmot_store::record_small_state_local_change_bg(
            nostrblue_protocol::marmot_types::MarmotSmallStateLocalChange::Archive {
                mls_group_id_hex: gid.to_string(),
                archived,
            },
        );
    }
}

pub fn accept_message_request(room_key: &str) {
    let key = room_key.to_string();
    mutate_dm_prefs(|p| {
        if !p
            .accepted_requests
            .iter()
            .any(|k| k.eq_ignore_ascii_case(&key))
        {
            p.accepted_requests.push(key.clone());
        }
        p.archived_rooms.retain(|k| !k.eq_ignore_ascii_case(&key));
    });
}

pub fn set_auto_decrypt_known_media(enabled: bool) {
    mutate_dm_prefs(|p| {
        p.auto_decrypt_known_media = enabled;
    });
}

fn recompute_all_conversation_unreads(our_hex: &str, read_map: &HashMap<String, u64>) {
    let active_key = ACTIVE_DM_CONVERSATION.peek().clone();
    let convo_store = CONVERSATIONS.resolve();
    let snapshot = convo_store.snapshot_entries();
    let mut any_changed = false;
    for (key, mut convo) in snapshot {
        let next_unread = if active_key.as_deref() == Some(convo.pubkey.as_str()) {
            0
        } else {
            let last_read = read_map.get(&convo.pubkey).copied().unwrap_or(0);
            compute_unread_for_messages(&convo.messages, our_hex, last_read)
        };
        if convo.unread_count != next_unread {
            convo.unread_count = next_unread;
            convo_store.insert_entry(key, convo);
            any_changed = true;
        }
    }
    if any_changed {
        bump_conversations_revision();
    }
}

/// True when `DM_LAST_READ` has not yet been hydrated for this session.
pub fn read_state_is_empty() -> bool {
    DM_LAST_READ.resolve().snapshot_entries().is_empty()
}

/// Maximum future clock skew honored when advancing local read cursors and
/// clamping sender-asserted inbox activity timestamps (5 min).
pub const MAX_CURSOR_FUTURE_SKEW_SECS: u64 = 300;
/// Messages timestamped further than 15 minutes in the future are ignored when
/// computing unread badge counts so spoofed future rumors cannot pin an
/// un-clearable unread badge after clamping read cursors.
pub(super) const MAX_UNREAD_FUTURE_SKEW_SECS: u64 = 900;

pub(super) fn clamp_read_cursor(now: u64, newest_ts: u64) -> u64 {
    now.max(newest_ts.min(now.saturating_add(MAX_CURSOR_FUTURE_SKEW_SECS)))
}

pub(super) fn is_countable_unread_ts(msg_ts: u64, last_read: u64, now: u64) -> bool {
    msg_ts > last_read && msg_ts <= now.saturating_add(MAX_UNREAD_FUTURE_SKEW_SECS)
}

pub fn is_countable_unread_ts_pub(msg_ts: u64, last_read: u64, now: u64) -> bool {
    is_countable_unread_ts(msg_ts, last_read, now)
}

pub(super) fn compute_unread_for_messages(
    messages: &[ConversationMessage],
    our_pubkey_hex: &str,
    last_read: u64,
) -> usize {
    let now = crate::platform::timestamp::now_secs();
    messages
        .iter()
        .filter(|m| {
            !nostrblue_protocol::event::tags_expired_at(m.tags(), now)
                && !m.sender().to_hex().eq_ignore_ascii_case(our_pubkey_hex)
                && is_countable_unread_ts(m.created_at().as_secs(), last_read, now)
        })
        .count()
}

/// Load persisted per-conversation last-read cursors and DM prefs for `pubkey_hex`,
/// recomputing unread counts on any already-loaded conversations.
pub fn load_read_state(pubkey_hex: &str) {
    let loaded = crate::platform::storage::get::<HashMap<String, u64>>(
        &read_state_storage_key(pubkey_hex),
    )
    .unwrap_or_default();
    let read_store = DM_LAST_READ.resolve();
    for (k, v) in &loaded {
        let prev = read_store.peek_entry(k).unwrap_or(0);
        if *v > prev {
            read_store.insert_entry(k.clone(), *v);
        }
    }
    if let Ok(local_prefs) =
        crate::platform::storage::get::<DmPrefsData>(&dm_prefs_storage_key(pubkey_hex))
    {
        for (k, v) in &local_prefs.last_read {
            let prev = read_store.peek_entry(k).unwrap_or(0);
            if *v > prev {
                read_store.insert_entry(k.clone(), *v);
            }
        }
        // Only let in-memory `DM_PREFS` govern explicit room lists if remote
        // `UserPrefsBlob` has already loaded; on cold boot `DM_PREFS` is still
        // default-empty, so `local_prefs` must hydrate it rather than be wiped.
        let current = DM_PREFS.peek().clone();
        let mut merged = if prefs_blob_loaded() {
            DmPrefsData::merge(&local_prefs, &current)
        } else {
            DmPrefsData::merge(&current, &local_prefs)
        };
        apply_legacy_marmot_opt_in_guard(&mut merged, Some(pubkey_hex));
        *DM_PREFS.write() = merged.clone();
        sync_marmot_opted_in_signal(&merged);
    } else {
        sync_marmot_opted_in_signal(&DM_PREFS.peek());
    }
    let snapshot = read_store.snapshot_entries();
    recompute_all_conversation_unreads(&pubkey_hex.to_ascii_lowercase(), &snapshot);
}

/// Mark a single DM conversation read up to `max(now, newest_message_ts)`.
pub fn mark_conversation_read(conversation_key: &str) {
    let convo_store = CONVERSATIONS.resolve();
    let newest_ts = convo_store
        .peek_entry(conversation_key)
        .and_then(|c| c.messages.last().map(|m| m.created_at().as_secs()))
        .unwrap_or(0);
    let cursor = clamp_read_cursor(crate::platform::timestamp::now_secs(), newest_ts);
    let read_store = DM_LAST_READ.resolve();
    let prev = read_store.peek_entry(conversation_key).unwrap_or(0);
    let advanced = cursor > prev;
    if advanced {
        read_store.insert_entry(conversation_key.to_string(), cursor);
    }
    if let Some(mut convo) = convo_store.peek_entry(conversation_key)
        && convo.unread_count != 0
    {
        convo.unread_count = 0;
        convo_store.insert_entry(conversation_key.to_string(), convo);
        bump_conversations_revision();
    }
    if advanced {
        persist_read_state(&read_store.snapshot_entries());
        maybe_sync_read_state_remote(false);
        bump_dm_ui_state_revision();
    }
}

/// Mark all DM conversations and active MLS groups read.
pub fn mark_all_conversations_read() {
    let now = crate::platform::timestamp::now_secs();
    let read_store = DM_LAST_READ.resolve();
    {
        let convo_store = CONVERSATIONS.resolve();
        let snapshot = convo_store.snapshot_entries();
        let mut any_changed = false;
        for (key, mut convo) in snapshot {
            let newest = convo
                .messages
                .last()
                .map(|m| m.created_at().as_secs())
                .unwrap_or(0);
            let cursor = clamp_read_cursor(now, newest);
            let prev = read_store.peek_entry(&key).unwrap_or(0);
            if cursor > prev {
                read_store.insert_entry(key.clone(), cursor);
            }
            if convo.unread_count != 0 {
                convo.unread_count = 0;
                convo_store.insert_entry(key, convo);
                any_changed = true;
            }
        }
        if any_changed {
            bump_conversations_revision();
        }
    }
    for group in crate::stores::social::marmot_store::MARMOT_GROUPS.peek().iter() {
        let newest = crate::stores::social::marmot_store::peek_group_messages(
            &group.mls_group_id_hex,
        )
        .last()
        .map(|m| m.created_at)
        .unwrap_or(0);
        let cursor = clamp_read_cursor(now, newest);
        let key = mls_read_key(&group.mls_group_id_hex);
        let prev = read_store.peek_entry(&key).unwrap_or(0);
        if cursor > prev {
            read_store.insert_entry(key, cursor);
        }
    }
    persist_read_state(&read_store.snapshot_entries());
    maybe_sync_read_state_remote(true);
    bump_dm_ui_state_revision();
}

/// Mark a Marmot MLS group read up to `max(now, newest_message_ts)`.
pub fn mark_mls_group_read(mls_group_id_hex: &str) {
    let normalized = mls_group_id_hex.trim().to_ascii_lowercase();
    let now = crate::platform::timestamp::now_secs();
    let msgs = crate::stores::social::marmot_store::peek_group_messages(&normalized);
    let newest_entry = msgs
        .iter()
        .filter(|m| {
            nostrblue_protocol::marmot_types::is_countable_marmot_unread_message(m, now)
        })
        .max_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.event_id.cmp(&b.event_id)));
    let newest = newest_entry.map(|m| m.created_at).unwrap_or(0);
    let newest_id = newest_entry
        .map(|m| m.event_id.to_ascii_lowercase())
        .unwrap_or_default();
    let cursor = clamp_read_cursor(now, newest);
    let key = mls_read_key(&normalized);
    let read_store = DM_LAST_READ.resolve();
    let prev = read_store.peek_entry(&key).unwrap_or(0);
    if cursor > prev {
        read_store.insert_entry(key, cursor);
        persist_read_state(&read_store.snapshot_entries());
        maybe_sync_read_state_remote(false);
        bump_dm_ui_state_revision();
        crate::stores::social::marmot_store::record_small_state_local_change_bg(
            nostrblue_protocol::marmot_types::MarmotSmallStateLocalChange::Read {
                mls_group_id_hex: normalized,
                read_at: cursor,
                read_message_id_hex: newest_id,
            },
        );
    }
}

/// Apply an incoming sibling `kind 475` read position monotonically without re-emitting.
pub fn apply_mls_read_from_small_state(mls_group_id_hex: &str, read_at: u64) {
    let normalized = mls_group_id_hex.trim().to_ascii_lowercase();
    let cursor = clamp_read_cursor(
        read_at.min(crate::platform::timestamp::now_secs().saturating_add(MAX_CURSOR_FUTURE_SKEW_SECS)),
        read_at,
    );
    let key = mls_read_key(&normalized);
    let read_store = DM_LAST_READ.resolve();
    let prev = read_store.peek_entry(&key).unwrap_or(0);
    if cursor > prev {
        read_store.insert_entry(key, cursor);
        persist_read_state(&read_store.snapshot_entries());
        bump_dm_ui_state_revision();
    }
}

/// Mark an arbitrary room key (e.g. `nip29:<relay>:<group_id>` or `nip28:<id>`) read.
pub fn mark_room_key_read(room_key: &str, newest_ts: u64) {
    let cursor = clamp_read_cursor(crate::platform::timestamp::now_secs(), newest_ts);
    let read_store = DM_LAST_READ.resolve();
    let prev = read_store.peek_entry(room_key).unwrap_or(0);
    if cursor > prev {
        read_store.insert_entry(room_key.to_string(), cursor);
        persist_read_state(&read_store.snapshot_entries());
        maybe_sync_read_state_remote(false);
        bump_dm_ui_state_revision();
    }
}

/// Unread message count for a single Marmot MLS group (O(1) per-group tracking).
pub fn mls_group_unread_count(mls_group_id_hex: &str) -> usize {
    let normalized = mls_group_id_hex.trim().to_ascii_lowercase();
    let our_hex = auth_store::AUTH_STATE
        .read()
        .pubkey
        .clone()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let key = mls_read_key(&normalized);
    let last_read = DM_LAST_READ
        .resolve()
        .get_tracked(&key)
        .unwrap_or(0);
    let now = crate::platform::timestamp::now_secs();
    crate::stores::social::marmot_store::get_group_messages_tracked(&normalized)
        .iter()
        .filter(|m| {
            nostrblue_protocol::marmot_types::is_countable_marmot_unread_message(m, now)
                && !m.sender_pubkey_hex.eq_ignore_ascii_case(&our_hex)
                && is_countable_unread_ts(m.created_at, last_read, now)
        })
        .count()
}

/// Total unread count across all enabled protocols in the unified `/dms` inbox.
///
/// Delegates to the single [`nostrblue_core::lifecycle::row_counts_for_badge`]
/// predicate inside [`crate::stores::social::unified_messages`] so sidebar
/// badges and conversation rows never drift or double-count.
pub fn total_unread_count() -> usize {
    crate::stores::social::unified_messages::total_dms_badge_count() as usize
}

/// Normalize one or more comma/whitespace-separated recipient pubkeys (`npub1…`
/// or 64-char hex) into the canonical sorted lowercase hex conversation key
/// `(conversation_key, sorted_peer_hexes)` matching [`classify_nip17_conversation`].
pub fn canonical_conversation_key(
    raw: &str,
    our_pubkey: Option<&str>,
) -> Result<(String, Vec<String>), String> {
    let our_hex = our_pubkey.and_then(|pk| PublicKey::parse(pk).ok().map(|p| p.to_hex()));
    let mut parsed: Vec<String> = Vec::new();
    for token in raw
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let pk = PublicKey::parse(token)
            .map_err(|e| format!("Invalid recipient pubkey '{}': {}", token, e))?;
        let hex = pk.to_hex();
        if !parsed.contains(&hex) {
            parsed.push(hex);
        }
    }
    if parsed.is_empty() {
        return Err("At least one valid recipient pubkey is required".to_string());
    }
    let mut peers: Vec<String> = match our_hex {
        Some(ref me) => {
            let without_me: Vec<String> = parsed.iter().filter(|p| *p != me).cloned().collect();
            if without_me.is_empty() {
                vec![me.clone()]
            } else {
                without_me
            }
        }
        None => parsed,
    };
    peers.sort();
    peers.dedup();
    let key = peers.join(",");
    Ok((key, peers))
}

/// True once at least one DM sync has completed in this session.
pub fn has_synced() -> bool {
    LAST_DM_SYNC.resolve().data().peek().as_secs() > 0
}

/// Clear DM caches (called on logout/account switch)
pub fn clear_caches() {
    if dioxus::core::Runtime::try_current().is_some() {
        CONVERSATIONS.resolve().clear_entries();
        *CONVERSATIONS_REVISION.write() = 0;
        DECRYPTED_BY_PARTNER.resolve().clear_entries();
        DM_DELIVERY_STATUS.resolve().clear_entries();
        DM_LAST_READ.resolve().clear_entries();
        DM_DRAFTS.resolve().clear_entries();
    }
    *LAST_DM_SYNC.resolve().data().write() = Timestamp::from(0);
    *DM_OLDEST_WRAP_TS.write() = None;
    *DM_HAS_MORE_HISTORY.write() = false;
    DM_RELAY_HISTORY.write().clear();
    let default_prefs = DmPrefsData::default();
    *DM_PREFS.write() = default_prefs.clone();
    sync_marmot_opted_in_signal(&default_prefs);
    *DM_UI_STATE_REVISION.write() = 0;
    LAST_REMOTE_READ_SYNC_SECS.store(0, std::sync::atomic::Ordering::Relaxed);
    clear_seen_dm_wraps();
    clear_last_send_warning();
    clear_unwrap_index_hydrated();
    clear_cloud_dm_drafts_state();
    clear_orphan_dm_tombstones_and_reactions();
    clear_recipient_delivery_cache();
    *ACTIVE_DM_CONVERSATION.write() = None;
    get_decrypt_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    get_gift_wrap_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

#[cfg(test)]
mod delivery_tests {
    use super::*;

    fn blank_record(expected_recipient_wraps: usize) -> DmDeliveryRecord {
        DmDeliveryRecord {
            status: DmDeliveryStatus::Sending,
            relays: vec!["wss://inbox.example.com".to_string()],
            conversation_key: "peer".to_string(),
            content: "hi".to_string(),
            reply_to: None,
            subject: None,
            expiration_secs: None,
            rumor: None,
            expected_recipient_wraps,
            expected_wrap_ids: std::collections::HashSet::new(),
            expected_self_wrap_id: None,
            recipient_wrap_outcomes: HashMap::new(),
            self_wrap_succeeded: None,
            accepted_relays: Vec::new(),
        }
    }

    #[test]
    fn self_wrap_alone_never_marks_recipient_dm_sent() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let rt = vdom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            let session_gen = auth_store::session_generation();
            let rid = EventId::from_byte_array([0x11; 32]);
            DM_DELIVERY_STATUS
                .resolve()
                .insert_entry(rid, blank_record(2));

            // Self-copy succeeds first -> MUST stay Sending!
            record_wrap_delivery_outcome(
                rid,
                "self-wrap".to_string(),
                false,
                true,
                vec!["wss://own.example.com".to_string()],
                None,
                session_gen,
            );
            assert_eq!(
                DM_DELIVERY_STATUS.resolve().peek_entry(&rid).unwrap().status,
                DmDeliveryStatus::Sending
            );

            // First recipient wrap succeeds -> still waiting on second recipient.
            record_wrap_delivery_outcome(
                rid,
                "rcpt-1".to_string(),
                true,
                true,
                vec!["wss://bob.example.com".to_string()],
                None,
                session_gen,
            );
            assert_eq!(
                DM_DELIVERY_STATUS.resolve().peek_entry(&rid).unwrap().status,
                DmDeliveryStatus::Sending
            );

            // Second recipient wrap fails -> Partial { ok: 1, total: 2 }.
            record_wrap_delivery_outcome(
                rid,
                "rcpt-2".to_string(),
                true,
                false,
                Vec::new(),
                Some("timeout".to_string()),
                session_gen,
            );
            assert_eq!(
                DM_DELIVERY_STATUS.resolve().peek_entry(&rid).unwrap().status,
                DmDeliveryStatus::Partial { ok: 1, total: 2 }
            );

            // Second recipient succeeds on retry -> Sent!
            record_wrap_delivery_outcome(
                rid,
                "rcpt-2".to_string(),
                true,
                true,
                vec!["wss://carol.example.com".to_string()],
                None,
                session_gen,
            );
            assert_eq!(
                DM_DELIVERY_STATUS.resolve().peek_entry(&rid).unwrap().status,
                DmDeliveryStatus::Sent { relay_count: 3 }
            );
            DM_DELIVERY_STATUS.resolve().clear_entries();
        });
    }

    #[test]
    fn dm_prefs_merge_is_monotonic_and_caps_at_250_rooms() {
        let mut local_read = HashMap::new();
        let mut remote_read = HashMap::new();
        for i in 0..300u64 {
            local_read.insert(format!("room-{i:03}"), 1000 + i);
        }
        remote_read.insert("room-010".to_string(), 9_999);
        remote_read.insert("room-299".to_string(), 500); // older than local -> local must win

        let local = DmPrefsData {
            last_read: local_read,
            ..Default::default()
        };
        let remote = DmPrefsData {
            last_read: remote_read,
            pinned_rooms: vec!["room-010".to_string()],
            muted_rooms: vec!["room-020".to_string()],
            archived_rooms: vec!["room-030".to_string()],
            accepted_requests: vec!["room-040".to_string()],
            auto_decrypt_known_media: false,
            ..Default::default()
        };
        let merged = DmPrefsData::merge(&local, &remote);
        assert_eq!(merged.last_read.len(), MAX_SYNCED_DM_READ_ROOMS);
        assert_eq!(merged.last_read.get("room-010").copied(), Some(9_999));
        assert_eq!(merged.last_read.get("room-299").copied(), Some(1_299));
        assert_eq!(merged.pinned_rooms, vec!["room-010".to_string()]);
        assert!(!merged.auto_decrypt_known_media);
    }

    #[test]
    fn unreachable_group_peer_marks_delivery_partial_not_sent() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let rt = vdom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            let session_gen = auth_store::session_generation();
            let rid = EventId::from_byte_array([0x22; 32]);
            let mut rec = blank_record(3);
            rec.recipient_wrap_outcomes
                .insert("unreachable-peer-3".to_string(), false);
            DM_DELIVERY_STATUS.resolve().insert_entry(rid, rec);

            record_wrap_delivery_outcome(
                rid,
                "rcpt-1".to_string(),
                true,
                true,
                vec!["wss://a.example.com".to_string()],
                None,
                session_gen,
            );
            record_wrap_delivery_outcome(
                rid,
                "rcpt-2".to_string(),
                true,
                true,
                vec!["wss://b.example.com".to_string()],
                None,
                session_gen,
            );
            assert_eq!(
                DM_DELIVERY_STATUS.resolve().peek_entry(&rid).unwrap().status,
                DmDeliveryStatus::Partial { ok: 2, total: 3 }
            );
            DM_DELIVERY_STATUS.resolve().clear_entries();
        });
    }

    #[test]
    fn idempotent_mute_and_archive_never_toggles_off() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let rt = vdom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            let default_prefs = DmPrefsData::default();
    *DM_PREFS.write() = default_prefs.clone();
    sync_marmot_opted_in_signal(&default_prefs);
            toggle_pin_room("room-a");
            toggle_mute_room("room-a");
            assert!(is_room_muted_peek("room-a"));
            mute_and_archive_room("room-a");
            assert!(is_room_muted_peek("room-a"));
            assert!(is_room_archived_peek("room-a"));
            assert!(!is_room_pinned("room-a"));
            // Second call must remain idempotent and never toggle off.
            mute_and_archive_room("room-a");
            assert!(is_room_muted_peek("room-a"));
            assert!(is_room_archived_peek("room-a"));
            let default_prefs = DmPrefsData::default();
    *DM_PREFS.write() = default_prefs.clone();
    sync_marmot_opted_in_signal(&default_prefs);
        });
    }

    #[test]
    fn dm_prefs_backward_compat_deserialization_populates_defaults() {
        let legacy_json = r#"{
            "last_read": {"peer1": 1234},
            "pinned_rooms": ["peer1"],
            "muted_rooms": ["peer2"],
            "archived_rooms": [],
            "accepted_requests": [],
            "auto_decrypt_known_media": true
        }"#;
        let parsed: DmPrefsData = serde_json::from_str(legacy_json).expect("parse legacy DmPrefsData");
        assert_eq!(
            parsed.enabled_chat_feeds,
            vec![ChatFeedType::Nip17, ChatFeedType::Nip04]
        );
        assert!(!parsed.marmot_opt_in_configured);
        assert_eq!(parsed.nip29_inbox_mode, Nip29InboxMode::Inline);
        assert_eq!(parsed.marmot_default_disappearing_secs, 0);
        assert!(!parsed.marmot_link_previews_enabled);
        assert!(parsed.room_notification_modes.is_empty());
        assert_eq!(
            lookup_notification_mode(&parsed, "peer2"),
            ChatNotificationMode::Muted
        );
        assert_eq!(
            lookup_notification_mode(&parsed, "peer1"),
            ChatNotificationMode::All
        );
    }

    #[test]
    fn local_failure_after_earlier_recipient_resolution_does_not_stick_in_sending() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let rt = vdom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            let session_gen = auth_store::session_generation();

            // Case A: recipient 1 resolves OK before recipient 2 fails locally -> Partial(1/2).
            let rid_partial = EventId::from_byte_array([0x33; 32]);
            DM_DELIVERY_STATUS
                .resolve()
                .insert_entry(rid_partial, blank_record(2));
            record_wrap_delivery_outcome(
                rid_partial,
                "rcpt-1".to_string(),
                true,
                true,
                vec!["wss://a.example.com".to_string()],
                None,
                session_gen,
            );
            assert_eq!(
                DM_DELIVERY_STATUS
                    .resolve()
                    .peek_entry(&rid_partial)
                    .unwrap()
                    .status,
                DmDeliveryStatus::Sending
            );
            apply_local_delivery_failures(
                rid_partial,
                vec!["local-rcpt-wrap-1".to_string()],
                false,
                Some("Failed to wrap recipient 2".to_string()),
            );
            assert_eq!(
                DM_DELIVERY_STATUS
                    .resolve()
                    .peek_entry(&rid_partial)
                    .unwrap()
                    .status,
                DmDeliveryStatus::Partial { ok: 1, total: 2 }
            );

            // Case B: recipient 1 fails on relay before recipient 2 fails locally -> Failed.
            let rid_failed = EventId::from_byte_array([0x44; 32]);
            DM_DELIVERY_STATUS
                .resolve()
                .insert_entry(rid_failed, blank_record(2));
            record_wrap_delivery_outcome(
                rid_failed,
                "rcpt-1".to_string(),
                true,
                false,
                Vec::new(),
                Some("relay rejected".to_string()),
                session_gen,
            );
            apply_local_delivery_failures(
                rid_failed,
                vec!["local-rcpt-wrap-1".to_string()],
                false,
                Some("Failed to wrap recipient 2".to_string()),
            );
            assert!(matches!(
                DM_DELIVERY_STATUS
                    .resolve()
                    .peek_entry(&rid_failed)
                    .unwrap()
                    .status,
                DmDeliveryStatus::Failed(_)
            ));

            DM_DELIVERY_STATUS.resolve().clear_entries();
        });
    }

    #[test]
    fn nip37_dm_draft_identifier_and_payload_round_trip() {
        let key = "ABCDEF0123456789";
        let id = nip37_dm_draft_identifier(key);
        assert_eq!(id, "dm:abcdef0123456789");
        // Idempotent if already prefixed
        assert_eq!(nip37_dm_draft_identifier(&id), "dm:abcdef0123456789");
        assert_eq!(
            parse_nip37_dm_draft_identifier(&id).as_deref(),
            Some("abcdef0123456789")
        );
        assert_eq!(parse_nip37_dm_draft_identifier("other:abc"), None);
        assert_eq!(parse_nip37_dm_draft_identifier("dm:   "), None);

        let reply_id = EventId::from_byte_array([0xab; 32]);
        let json = build_dm_draft_payload_json(
            "11".repeat(32).as_str(),
            "peer1,peer2",
            "Draft secret note",
            Some(reply_id),
            Some("Planning"),
        )
        .expect("serializes DM draft payload");
        let decoded = parse_dm_draft_payload_json(&json).expect("parses DM draft payload");
        assert_eq!(decoded, "Draft secret note");

        // Wrong kind in payload is rejected
        let wrong_kind = r#"{"kind":30023,"content":"article"}"#;
        assert!(parse_dm_draft_payload_json(wrong_kind).is_err());
    }

    #[test]
    fn per_recipient_delivery_status_tracks_delivered_failed_and_missing_inbox() {
        let _dm_lock = super::DM_STORE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let rid = EventId::from_byte_array([0x55; 32]);
        let pk_ok = "11".repeat(32);
        let pk_missing = "22".repeat(32);
        let pk_fail = "33".repeat(32);

        set_recipient_delivery_snapshot(
            rid,
            vec![
                RecipientDeliveryInfo {
                    pubkey_hex: pk_ok.clone(),
                    status: RecipientDeliveryStatus::Sending,
                    relays: vec!["wss://relay.one".to_string()],
                    wrap_event_id: None,
                },
                RecipientDeliveryInfo {
                    pubkey_hex: pk_missing.clone(),
                    status: RecipientDeliveryStatus::NoInboxRelays,
                    relays: Vec::new(),
                    wrap_event_id: None,
                },
                RecipientDeliveryInfo {
                    pubkey_hex: pk_fail.clone(),
                    status: RecipientDeliveryStatus::Sending,
                    relays: vec!["wss://relay.two".to_string()],
                    wrap_event_id: None,
                },
            ],
        );

        bind_recipient_wrap_id(rid, &pk_ok, "wrap-ok".to_string());
        bind_recipient_wrap_id(rid, &pk_fail, "wrap-fail".to_string());
        mark_recipient_wrap_outcome(rid, "wrap-ok", true, None);
        mark_recipient_wrap_outcome(rid, "wrap-fail", false, Some("relay timeout"));

        let statuses = get_recipient_delivery_statuses(&rid);
        assert_eq!(statuses.len(), 3);
        assert_eq!(statuses[0].status, RecipientDeliveryStatus::Delivered);
        assert_eq!(statuses[1].status, RecipientDeliveryStatus::NoInboxRelays);
        assert_eq!(
            statuses[2].status,
            RecipientDeliveryStatus::Failed("relay timeout".to_string())
        );

        clear_recipient_delivery_cache();
        assert!(get_recipient_delivery_statuses(&rid).is_empty());
    }
}

