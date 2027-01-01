//! NIP-29 Relay-Hosted Groups Store
//!
//! Supports modern NIP-29 relay-hosted groups including:
//! - Metadata (`39000` with banner, supported kinds, LiveKit flag, `parent`/`child` subgroups)
//! - Admins (`39001`), Members (`39002`), Roles (`39003`), LiveKit AV Presence (`39004`),
//!   and Server-Backed Pinned Events (`39005` / `9010`, preserving `e` and `a` pins verbatim)
//! - Chat (`9`/`10`), inline Polls (`1068`), NIP-7D Threads (`11`) + NIP-22 Comments (`1111`)
//!   with legacy `12` read fallback, verified live Zaps (`9735`), and NIP-51 `kind:10009`
//!   public + NIP-44 private groups & relay servers
//! - NIP-43 best-effort relay join/claim (`28934`/`28935`)
//! - Cross-relay Migration & Fork Detection (`migration.rs`)
//! - Encrypted mute & view-mode sync via NIP-78 `UserPrefsBlob`

mod fetch;
pub mod migration;
mod publish;

pub use fetch::*;
pub use migration::{
    detect_migrations_for_group, record_admin_signed_activity, record_group_admins,
    reset_admin_cache, GroupMigrationAlert,
};
pub use publish::*;

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::utils::event::first_tag_value;
use crate::utils::format::truncate_pubkey;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};

pub const KIND_GROUP_METADATA: u16 = 39000;
pub const KIND_GROUP_ADMINS: u16 = 39001;
pub const KIND_GROUP_MEMBERS: u16 = 39002;
pub const KIND_GROUP_ROLES: u16 = 39003;
pub const KIND_GROUP_LIVEKIT: u16 = 39004;
pub const KIND_GROUP_PINNED: u16 = 39005;
pub const KIND_PUT_USER: u16 = 9000;
pub const KIND_REMOVE_USER: u16 = 9001;
pub const KIND_EDIT_METADATA: u16 = 9002;
pub const KIND_DELETE_EVENT: u16 = 9005;
pub const KIND_CREATE_GROUP: u16 = 9007;
pub const KIND_DELETE_GROUP: u16 = 9008;
pub const KIND_CREATE_INVITE: u16 = 9009;
pub const KIND_PIN_EVENT: u16 = 9010;
pub const KIND_JOIN_REQUEST: u16 = 9021;
pub const KIND_LEAVE_REQUEST: u16 = 9022;
pub const KIND_CHAT_MESSAGE: u16 = 9;
pub const KIND_CHAT_MESSAGE_ALT: u16 = 10;
pub const KIND_GROUP_NOTE: u16 = 11;
pub const KIND_GROUP_NOTE_REPLY: u16 = 12;
pub const KIND_NIP22_COMMENT: u16 = 1111;
pub const KIND_POLL: u16 = 1068;
pub const KIND_ZAP_RECEIPT: u16 = 9735;
pub const KIND_USER_GROUPS_LIST: u16 = 10009;
pub const KIND_NIP43_JOIN: u16 = 28934;
pub const KIND_NIP43_CLAIM: u16 = 28935;

pub const RECOMMENDED_GROUP_RELAYS: &[&str] = &[
    "wss://groups.0xchat.com",
    "wss://relay.highlighter.com",
    "wss://groups.fiatjaf.com",
    "wss://relay.groups.nip29.com",
];

const GROUP_CACHE_SIZE: usize = 250;
const MESSAGE_CACHE_SIZE: usize = 1000;

/// Synced preference for how `/groups` lists joined groups.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupViewMode {
    #[default]
    ByRelay,
    Flat,
}

/// Encrypted preference payload stored inside NIP-78 `UserPrefsBlob`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupsPrefsData {
    #[serde(default)]
    pub muted_groups: Vec<String>,
    #[serde(default)]
    pub view_mode: GroupViewMode,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub id: String,
    pub relay_url: String,
    pub name: Option<String>,
    pub about: Option<String>,
    pub picture: Option<String>,
    pub banner: Option<String>,
    pub is_private: bool,
    pub is_restricted: bool,
    pub is_hidden: bool,
    pub is_closed: bool,
    /// NIP-29 `supported_kinds` restriction from `kind:39000`:
    /// - `None`: tag absent (default / unrestricted)
    /// - `Some(vec![])`: explicit empty `["supported_kinds"]` tag (e.g. AV-only / no text kinds)
    /// - `Some(kinds)`: explicitly permitted event kinds
    pub supported_kinds: Option<Vec<u16>>,
    pub has_livekit: bool,
    pub parent_id: Option<String>,
    pub child_ids: Vec<String>,
    pub created_at: u64,
    pub event: Option<NostrEvent>,
    /// True when the relay's NIP-11 signing key (`self` or `pubkey`) was fetched
    /// and matched the kind-39000 event's author; false when NIP-11 could not be
    /// fetched (e.g. missing CORS headers on Web).
    pub relay_verified: bool,
}

/// Server-backed NIP-29 pinned item (`kind:39005` / `kind:9010`), preserving
/// both event (`e`) and addressable (`a`) pins verbatim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupPin {
    Event {
        id: String,
        relay_hint: Option<String>,
    },
    Address {
        coordinate: String,
        relay_hint: Option<String>,
    },
}

impl GroupPin {
    pub fn event_id(&self) -> Option<&str> {
        match self {
            Self::Event { id, .. } => Some(id.as_str()),
            Self::Address { .. } => None,
        }
    }

    pub fn to_tag(&self) -> Tag {
        match self {
            Self::Event { id, relay_hint } => {
                let mut vals = vec![id.clone()];
                if let Some(r) = relay_hint.as_deref().filter(|s| !s.is_empty()) {
                    vals.push(r.to_string());
                }
                Tag::custom("e", vals)
            }
            Self::Address {
                coordinate,
                relay_hint,
            } => {
                let mut vals = vec![coordinate.clone()];
                if let Some(r) = relay_hint.as_deref().filter(|s| !s.is_empty()) {
                    vals.push(r.to_string());
                }
                Tag::custom("a", vals)
            }
        }
    }
}

/// Presence-only LiveKit AV room state (`kind:39004`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupLivePresence {
    pub participants: Vec<String>,
    pub updated_at: u64,
}

/// Build the NIP-19 `naddr1…` for a group's `kind:39000` event.
pub fn group_naddr(group: &Group) -> Option<String> {
    let relay_pk = group.event.as_ref().map(|event| event.pubkey)?;
    let coordinate = Coordinate::new(Kind::Custom(KIND_GROUP_METADATA), relay_pk).identifier(&group.id);
    let relay_url = RelayUrl::parse(&group.relay_url).ok()?;
    nostr::nips::nip19::Nip19Coordinate::new(coordinate, vec![relay_url])
        .to_bech32()
        .ok()
}

/// The link that opens this group in a Nostr app (`nostr:naddr1…`).
pub fn share_uri(group: &Group) -> Option<String> {
    group_naddr(group).map(|naddr| format!("nostr:{naddr}"))
}

/// Build an invite deep link (`nostr:naddr1…?invite=<code>`) for a group.
pub fn share_invite_uri(group: &Group, invite_code: &str) -> Option<String> {
    let naddr = group_naddr(group)?;
    let encoded_code = urlencoding::encode(invite_code);
    Some(format!("nostr:{naddr}?invite={encoded_code}"))
}

#[derive(Clone, Debug, PartialEq)]
pub enum SystemMessageType {
    UserJoined {
        pubkey: String,
    },
    UserLeft {
        pubkey: String,
    },
    MessageDeleted {
        by: String,
    },
    ZapReceived {
        sender: String,
        recipient: String,
        amount_sats: u64,
        comment: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct GroupMessage {
    pub id: String,
    pub group_id: String,
    pub author: String,
    pub content: String,
    pub created_at: u64,
    pub reply_to: Option<String>,
    pub reactions: HashMap<String, Vec<String>>,
    pub event: NostrEvent,
    pub is_system: bool,
    pub system_type: Option<SystemMessageType>,
    pub edited: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JoinRequest {
    pub id: String,
    pub group_id: String,
    pub author: String,
    pub content: String,
    pub invite_code: Option<String>,
    pub created_at: u64,
    pub event: NostrEvent,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GroupNote {
    pub id: String,
    pub group_id: String,
    pub author: String,
    pub title: Option<String>,
    pub content: String,
    pub created_at: u64,
    pub reply_to: Option<String>,
    pub root_id: Option<String>,
    pub reactions: HashMap<String, Vec<String>>,
    pub event: NostrEvent,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GroupAdmin {
    pub pubkey: String,
    pub role: String,
    pub roles: Vec<String>,
    pub permissions: Vec<GroupAdminPermission>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GroupRole {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupAdminPermission {
    AddUser,
    RemoveUser,
    EditMetadata,
    AddPermission,
    RemovePermission,
    DeleteEvent,
    EditGroupStatus,
    DeleteGroup,
    CreateInvite,
}

impl GroupAdminPermission {
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "add-user" | "put-user" => Some(Self::AddUser),
            "remove-user" => Some(Self::RemoveUser),
            "edit-metadata" => Some(Self::EditMetadata),
            "add-permission" => Some(Self::AddPermission),
            "remove-permission" => Some(Self::RemovePermission),
            "delete-event" => Some(Self::DeleteEvent),
            "edit-group-status" => Some(Self::EditGroupStatus),
            "delete-group" => Some(Self::DeleteGroup),
            "create-invite" => Some(Self::CreateInvite),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum GroupMembershipStatus {
    Admin { role: String },
    Member,
    NotInGroupButKnown,
    Pending,
    NotInGroup,
}

static GROUPS_CACHE: LazyLock<Mutex<LruCache<String, Group>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(GROUP_CACHE_SIZE).unwrap())));

static MESSAGES_CACHE: LazyLock<Mutex<LruCache<String, GroupMessage>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(MESSAGE_CACHE_SIZE).unwrap())));

static GROUP_MEMBERS_CACHE: LazyLock<Mutex<HashMap<String, HashSet<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static GROUP_ADMINS_CACHE: GlobalEntityStore<String, Vec<GroupAdmin>> =
    Global::new(|| EntityMap::new(GROUP_CACHE_SIZE));

static GROUP_MEMBERSHIP_CACHE: LazyLock<Mutex<HashMap<String, GroupMembershipStatus>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub static GROUPS_LOADING: GlobalSignal<bool> = GlobalSignal::new(|| false);
pub static GROUP_INITIALIZED: GlobalSignal<bool> = GlobalSignal::new(|| false);

static PREVIOUS_EVENTS_CACHE: LazyLock<Mutex<HashMap<String, Vec<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static GROUP_ROLES_CACHE: GlobalEntityStore<String, Vec<GroupRole>> =
    Global::new(|| EntityMap::new(GROUP_CACHE_SIZE));

static GROUP_JOIN_REQUESTS_CACHE: LazyLock<Mutex<HashMap<String, Vec<JoinRequest>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static MUTED_GROUPS: GlobalSignal<HashSet<String>> = GlobalSignal::new(HashSet::new);

pub static GROUP_VIEW_MODE: GlobalSignal<GroupViewMode> = GlobalSignal::new(GroupViewMode::default);

/// User's saved NIP-29 relay servers from `kind:10009` `r` tags.
pub static USER_GROUP_RELAYS: GlobalSignal<Vec<String>> = GlobalSignal::new(Vec::new);

static GROUP_PINNED_CACHE: GlobalEntityStore<String, Vec<GroupPin>> =
    Global::new(|| EntityMap::new(GROUP_CACHE_SIZE));

static GROUP_LIVE_PRESENCE: GlobalEntityStore<String, GroupLivePresence> =
    Global::new(|| EntityMap::new(GROUP_CACHE_SIZE));

static GROUP_NOTES_CACHE: LazyLock<Mutex<LruCache<String, GroupNote>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(250).unwrap())));

/// Reset all account-scoped group state on logout (called from `account_reset.rs`)
/// so private group metadata, messages, members, roles, join requests, and admin
/// migration caches never leak across account switches.
pub fn reset_account_state() {
    GROUPS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    MESSAGES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    GROUP_MEMBERS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    GROUP_MEMBERSHIP_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    PREVIOUS_EVENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    GROUP_JOIN_REQUESTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    GROUP_NOTES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    reset_admin_cache();
    if dioxus::core::Runtime::try_current().is_some() {
        MUTED_GROUPS.write().clear();
        *GROUP_VIEW_MODE.write() = GroupViewMode::default();
        USER_GROUP_RELAYS.write().clear();
        GROUP_ADMINS_CACHE.resolve().clear_entries();
        GROUP_ROLES_CACHE.resolve().clear_entries();
        GROUP_PINNED_CACHE.resolve().clear_entries();
        GROUP_LIVE_PRESENCE.resolve().clear_entries();
        *GROUPS_LOADING.write() = false;
        *GROUP_INITIALIZED.write() = false;
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod account_reset_test_hooks {
    use super::*;

    pub fn seed() {
        let group = "wss://groups.example'abc";
        GROUP_MEMBERSHIP_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(group.to_string(), GroupMembershipStatus::Member);
        MUTED_GROUPS.write().insert(group.to_string());
        *GROUP_VIEW_MODE.write() = GroupViewMode::Flat;
        USER_GROUP_RELAYS
            .write()
            .push("wss://groups.example".to_string());
        GROUP_PINNED_CACHE.resolve().insert_entry(
            group.to_string(),
            vec![GroupPin::Event {
                id: "note-id".to_string(),
                relay_hint: None,
            }],
        );
        *GROUP_INITIALIZED.write() = true;
    }

    pub fn is_cleared() -> bool {
        GROUP_MEMBERSHIP_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
            && MUTED_GROUPS.read().is_empty()
            && *GROUP_VIEW_MODE.read() == GroupViewMode::default()
            && USER_GROUP_RELAYS.read().is_empty()
            && GROUP_PINNED_CACHE.resolve().snapshot_entries().is_empty()
            && !*GROUP_INITIALIZED.read()
    }
}

// ─── UserPrefsBlob Sync Helpers ─────────────────────────────────────────────

pub fn snapshot_groups_prefs() -> Option<GroupsPrefsData> {
    dioxus::core::Runtime::try_current()?;
    let mut muted: Vec<String> = MUTED_GROUPS.peek().iter().cloned().collect();
    muted.sort();
    let view_mode = *GROUP_VIEW_MODE.peek();
    if muted.is_empty() && view_mode == GroupViewMode::default() {
        None
    } else {
        Some(GroupsPrefsData {
            muted_groups: muted,
            view_mode,
        })
    }
}

pub fn apply_groups_prefs(prefs: &GroupsPrefsData) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let set: HashSet<String> = prefs
        .muted_groups
        .iter()
        .map(|entry| {
            if let Some((relay, group_id)) = entry.split_once('\'') {
                group_id_from_parts(relay, group_id)
            } else {
                entry.clone()
            }
        })
        .collect();
    *MUTED_GROUPS.write() = set;
    *GROUP_VIEW_MODE.write() = prefs.view_mode;
}

fn schedule_groups_prefs_save() {
    crate::platform::spawn::spawn_forever_catch_unwind("save_groups_prefs", async {
        crate::lifecycle::run_prefs_enqueue_main_hooks().await;
    });
}

pub fn set_group_view_mode(mode: GroupViewMode) {
    if *GROUP_VIEW_MODE.peek() != mode {
        *GROUP_VIEW_MODE.write() = mode;
        schedule_groups_prefs_save();
    }
}

// ─── URL & Key Helpers ──────────────────────────────────────────────────────

/// Normalize a NIP-29 group relay URL consistently across cache keys, metadata,
/// and `kind:10009` list entries (trims whitespace, canonicalizes scheme/host via
/// `RelayUrl` when valid, and strips trailing slashes).
pub fn normalize_group_relay_url(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(parsed) = RelayUrl::parse(trimmed) {
        return parsed.to_string().trim_end_matches('/').to_string();
    }
    trimmed.trim_end_matches('/').to_ascii_lowercase()
}

pub fn encode_relay_url(url: &str) -> String {
    let normalized = normalize_group_relay_url(url);
    URL_SAFE_NO_PAD.encode(normalized.as_bytes())
}

pub fn decode_relay_url(encoded: &str) -> std::result::Result<String, String> {
    URL_SAFE_NO_PAD
        .decode(encoded.as_bytes())
        .map(|bytes| normalize_group_relay_url(&String::from_utf8_lossy(&bytes)))
        .map_err(|e| format!("Invalid relay URL encoding: {e}"))
}

pub fn group_id_from_parts(relay_url: &str, group_id: &str) -> String {
    format!("{}'{}", normalize_group_relay_url(relay_url), group_id)
}

// ─── Cache Accessors ────────────────────────────────────────────────────────

pub fn cache_group(group: &Group) {
    let key = group_id_from_parts(&group.relay_url, &group.id);
    GROUPS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(key, group.clone());
}

pub fn cache_groups(groups: &[Group]) {
    let mut cache = GROUPS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for group in groups {
        let key = group_id_from_parts(&group.relay_url, &group.id);
        cache.put(key, group.clone());
    }
}

pub fn get_cached_group(relay_url: &str, group_id: &str) -> Option<Group> {
    let key = group_id_from_parts(relay_url, group_id);
    GROUPS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&key)
        .cloned()
}

pub fn cache_messages(msgs: &[GroupMessage]) {
    let mut cache = MESSAGES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for msg in msgs {
        cache.put(msg.id.clone(), msg.clone());
    }
}

pub fn cache_members(relay_url: &str, group_id: &str, members: HashSet<String>) {
    let key = group_id_from_parts(relay_url, group_id);
    GROUP_MEMBERS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, members);
}

pub fn get_cached_members(relay_url: &str, group_id: &str) -> HashSet<String> {
    let key = group_id_from_parts(relay_url, group_id);
    GROUP_MEMBERS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
        .unwrap_or_default()
}

/// Return followed pubkeys (from the user's contact list cache) who are known
/// members of this group, for `"Alice, Bob +K you follow"` social proof badges.
pub fn followed_members_in_group(relay_url: &str, group_id: &str) -> Vec<String> {
    let members = get_cached_members(relay_url, group_id);
    let mut followed: Vec<String> = members
        .into_iter()
        .filter(|pk| crate::stores::nostr_client::is_following_cached(pk))
        .collect();
    followed.sort();
    followed
}

pub fn cache_admins(relay_url: &str, group_id: &str, admins: Vec<GroupAdmin>) {
    if dioxus::core::Runtime::try_current().is_some() {
        let key = group_id_from_parts(relay_url, group_id);
        GROUP_ADMINS_CACHE.resolve().insert_entry(key, admins);
    }
}

pub fn get_cached_admins(relay_url: &str, group_id: &str) -> Vec<GroupAdmin> {
    if dioxus::core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    let key = group_id_from_parts(relay_url, group_id);
    GROUP_ADMINS_CACHE
        .resolve()
        .get_tracked(&key)
        .unwrap_or_default()
}

pub fn cache_membership(relay_url: &str, group_id: &str, status: GroupMembershipStatus) {
    let key = group_id_from_parts(relay_url, group_id);
    GROUP_MEMBERSHIP_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, status);
}

pub fn is_group_admin(relay_url: &str, group_id: &str, user_pubkey: &str) -> bool {
    let admins = get_cached_admins(relay_url, group_id);
    admins
        .iter()
        .any(|a| a.pubkey.eq_ignore_ascii_case(user_pubkey))
}

fn role_implies_permission(role: &str, perm: &GroupAdminPermission) -> bool {
    match role.trim().to_ascii_lowercase().as_str() {
        "" | "admin" | "administrator" | "owner" | "founder" | "creator" | "superuser" => true,
        "moderator" | "mod" => matches!(
            perm,
            GroupAdminPermission::AddUser
                | GroupAdminPermission::RemoveUser
                | GroupAdminPermission::DeleteEvent
                | GroupAdminPermission::CreateInvite
        ),
        "janitor" => matches!(perm, GroupAdminPermission::DeleteEvent),
        "inviter" | "recruiter" => matches!(
            perm,
            GroupAdminPermission::CreateInvite | GroupAdminPermission::AddUser
        ),
        "editor" => matches!(perm, GroupAdminPermission::EditMetadata),
        // Unknown custom relay-defined roles without explicit permission tokens
        // fail closed instead of escalating to destructive super-admin privileges.
        _ => false,
    }
}

/// Evaluate whether `user_pubkey` has `perm` in `admins` (`kind:39001`).
///
/// Honors explicit granular permission tokens when supplied by the relay;
/// otherwise checks all assigned roles on the entry (supporting multi-role
/// `["p", pk, role1, role2, ...]` tags and fine-grained built-in role tiers).
pub fn admin_can(
    relay_url: &str,
    group_id: &str,
    user_pubkey: &str,
    perm: GroupAdminPermission,
) -> bool {
    let admins = get_cached_admins(relay_url, group_id);
    admin_entry_can(&admins, user_pubkey, perm)
}

pub(crate) fn admin_entry_can(
    admins: &[GroupAdmin],
    user_pubkey: &str,
    perm: GroupAdminPermission,
) -> bool {
    let Some(entry) = admins
        .iter()
        .find(|a| a.pubkey.eq_ignore_ascii_case(user_pubkey))
    else {
        return false;
    };
    if !entry.permissions.is_empty() {
        return entry.permissions.contains(&perm);
    }
    if entry.roles.is_empty() {
        return role_implies_permission(&entry.role, &perm);
    }
    entry
        .roles
        .iter()
        .any(|role| role_implies_permission(role, &perm))
}

pub fn cache_live_presence(relay_url: &str, group_id: &str, presence: GroupLivePresence) {
    if dioxus::core::Runtime::try_current().is_some() {
        let key = group_id_from_parts(relay_url, group_id);
        GROUP_LIVE_PRESENCE.resolve().insert_entry(key, presence);
    }
}

pub fn get_live_presence_tracked(relay_url: &str, group_id: &str) -> Option<GroupLivePresence> {
    dioxus::core::Runtime::try_current()?;
    let key = group_id_from_parts(relay_url, group_id);
    GROUP_LIVE_PRESENCE.resolve().get_tracked(&key)
}

/// Record a recent *other-author* event ID for optional NIP-29 `previous` retry.
/// Never records the local user's own pubkey (prohibited by NIP-29).
pub fn track_previous_event(
    relay_url: &str,
    group_id: &str,
    event_id: &str,
    author_pubkey: &str,
) {
    if let Some(me) = crate::stores::auth_store::get_pubkey()
        && me.eq_ignore_ascii_case(author_pubkey)
    {
        return;
    }
    let key = group_id_from_parts(relay_url, group_id);
    let mut cache = PREVIOUS_EVENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let entries = cache.entry(key).or_default();
    if !entries.contains(&event_id.to_string()) {
        entries.push(event_id.to_string());
        if entries.len() > 50 {
            entries.remove(0);
        }
    }
}

pub fn get_previous_refs(relay_url: &str, group_id: &str, count: usize) -> Vec<String> {
    let key = group_id_from_parts(relay_url, group_id);
    let cache = PREVIOUS_EVENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache
        .get(&key)
        .map(|entries| {
            entries
                .iter()
                .rev()
                .take(count)
                .map(|id| id.chars().take(8).collect::<String>())
                .collect()
        })
        .unwrap_or_default()
}

pub fn cache_roles(relay_url: &str, group_id: &str, roles: Vec<GroupRole>) {
    if dioxus::core::Runtime::try_current().is_some() {
        let key = group_id_from_parts(relay_url, group_id);
        GROUP_ROLES_CACHE.resolve().insert_entry(key, roles);
    }
}

pub fn get_cached_roles(relay_url: &str, group_id: &str) -> Vec<GroupRole> {
    if dioxus::core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    let key = group_id_from_parts(relay_url, group_id);
    GROUP_ROLES_CACHE
        .resolve()
        .get_tracked(&key)
        .unwrap_or_default()
}

pub fn cache_join_requests(relay_url: &str, group_id: &str, requests: Vec<JoinRequest>) {
    let key = group_id_from_parts(relay_url, group_id);
    GROUP_JOIN_REQUESTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, requests);
}

pub fn ignore_join_request(relay_url: &str, group_id: &str, request_id: &str) {
    let key = group_id_from_parts(relay_url, group_id);
    if let Some(requests) = GROUP_JOIN_REQUESTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_mut(&key)
    {
        requests.retain(|r| r.id != request_id);
    }
}

pub fn is_group_muted(relay_url: &str, group_id: &str) -> bool {
    let key = group_id_from_parts(relay_url, group_id);
    MUTED_GROUPS.read().contains(&key)
}

pub fn toggle_group_mute(relay_url: &str, group_id: &str) {
    let key = group_id_from_parts(relay_url, group_id);
    {
        let mut muted = MUTED_GROUPS.write();
        if muted.contains(&key) {
            muted.remove(&key);
        } else {
            muted.insert(key);
        }
    }
    schedule_groups_prefs_save();
}

pub fn cache_pinned(relay_url: &str, group_id: &str, pinned: Vec<GroupPin>) {
    if dioxus::core::Runtime::try_current().is_some() {
        let key = group_id_from_parts(relay_url, group_id);
        GROUP_PINNED_CACHE.resolve().insert_entry(key, pinned);
    }
}

pub fn get_cached_pinned(relay_url: &str, group_id: &str) -> Vec<GroupPin> {
    if dioxus::core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    let key = group_id_from_parts(relay_url, group_id);
    GROUP_PINNED_CACHE
        .resolve()
        .get_tracked(&key)
        .unwrap_or_default()
}

pub fn is_pinned(relay_url: &str, group_id: &str, event_id: &str) -> bool {
    get_cached_pinned(relay_url, group_id)
        .iter()
        .any(|p| p.event_id().is_some_and(|id| id.eq_ignore_ascii_case(event_id)))
}

// ─── Parsers ────────────────────────────────────────────────────────────────

pub fn parse_group_metadata(event: &NostrEvent, relay_url: &str) -> Option<Group> {
    if event.kind.as_u16() != KIND_GROUP_METADATA {
        return None;
    }
    let id = event
        .tags
        .iter()
        .find(|t| t.kind() == "d")
        .and_then(|t| t.content())
        .map(|s| s.to_string())?;
    let name = first_tag_value(&event.tags, "name");
    let about = first_tag_value(&event.tags, "about");
    let picture = first_tag_value(&event.tags, "picture");
    let banner = first_tag_value(&event.tags, "banner");
    let is_private = has_tag(&event.tags, "private");
    let is_restricted = has_tag(&event.tags, "restricted");
    let is_hidden = has_tag(&event.tags, "hidden");
    let is_closed = has_tag(&event.tags, "closed");
    let has_livekit = has_tag(&event.tags, "livekit");
    let parent_id = first_tag_value(&event.tags, "parent");
    let child_ids: Vec<String> = event
        .tags
        .iter()
        .filter_map(|t| {
            let s = t.as_slice();
            if s.first().map(String::as_str) == Some("child") {
                s.get(1).filter(|v| !v.is_empty()).cloned()
            } else {
                None
            }
        })
        .collect();
    let mut has_supported_kinds_tag = false;
    let mut supported_kinds: Vec<u16> = Vec::new();
    for t in event.tags.iter() {
        let s = t.as_slice();
        if matches!(
            s.first().map(String::as_str),
            Some("supported_kinds") | Some("supported-kinds") | Some("k") | Some("kind")
        ) {
            has_supported_kinds_tag = true;
            for raw in s.iter().skip(1) {
                if let Ok(k) = raw.parse::<u16>()
                    && !supported_kinds.contains(&k)
                {
                    supported_kinds.push(k);
                }
            }
        }
    }

    Some(Group {
        id,
        relay_url: normalize_group_relay_url(relay_url),
        name,
        about,
        picture,
        banner,
        is_private,
        is_restricted,
        is_hidden,
        is_closed,
        supported_kinds: has_supported_kinds_tag.then_some(supported_kinds),
        has_livekit,
        parent_id,
        child_ids,
        created_at: event.created_at.as_secs(),
        event: Some(event.clone()),
        relay_verified: false,
    })
}

pub fn parse_group_pins(event: &NostrEvent) -> Vec<GroupPin> {
    if event.kind.as_u16() != KIND_GROUP_PINNED && event.kind.as_u16() != KIND_PIN_EVENT {
        return Vec::new();
    }
    let mut out = Vec::new();
    for t in event.tags.iter() {
        let s = t.as_slice();
        match s.first().map(String::as_str) {
            Some("e") => {
                if let Some(id) = s.get(1).filter(|v| !v.is_empty()) {
                    let relay_hint = s.get(2).filter(|v| !v.is_empty()).cloned();
                    out.push(GroupPin::Event {
                        id: id.clone(),
                        relay_hint,
                    });
                }
            }
            Some("a") => {
                if let Some(coord) = s.get(1).filter(|v| !v.is_empty()) {
                    let relay_hint = s.get(2).filter(|v| !v.is_empty()).cloned();
                    out.push(GroupPin::Address {
                        coordinate: coord.clone(),
                        relay_hint,
                    });
                }
            }
            _ => {}
        }
    }
    out
}

pub fn parse_group_live_presence(event: &NostrEvent) -> GroupLivePresence {
    if event.kind.as_u16() != KIND_GROUP_LIVEKIT {
        return GroupLivePresence::default();
    }
    let mut participants: Vec<String> = Vec::new();
    for t in event.tags.iter() {
        let s = t.as_slice();
        if s.first().map(String::as_str) == Some("participant")
            && let Some(raw_pk) = s.get(1).map(|v| v.trim()).filter(|v| !v.is_empty())
        {
            let pk = raw_pk.to_ascii_lowercase();
            if !participants.contains(&pk) {
                participants.push(pk);
            }
        }
    }
    GroupLivePresence {
        participants,
        updated_at: event.created_at.as_secs(),
    }
}

pub fn parse_group_message(event: &NostrEvent) -> Option<GroupMessage> {
    let kind = event.kind.as_u16();
    if kind != KIND_CHAT_MESSAGE && kind != KIND_CHAT_MESSAGE_ALT && kind != KIND_POLL {
        return None;
    }
    let group_id = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("h"))
        .and_then(|t| t.as_slice().get(1).cloned())?;
    let reply_to = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("q"))
        .and_then(|t| t.as_slice().get(1).cloned());
    Some(GroupMessage {
        id: event.id.to_hex(),
        group_id,
        author: event.pubkey.to_hex(),
        content: event.content.clone(),
        created_at: event.created_at.as_secs(),
        reply_to,
        reactions: HashMap::new(),
        event: event.clone(),
        is_system: false,
        system_type: None,
        edited: false,
    })
}

/// Parse the group-admin list (`kind:39001`), collecting all role labels from
/// tag indices `2..` and merging multiple `p` tags for the same pubkey.
pub fn parse_group_admins(event: &NostrEvent) -> Vec<GroupAdmin> {
    if event.kind.as_u16() != KIND_GROUP_ADMINS {
        return Vec::new();
    }
    let mut admins: Vec<GroupAdmin> = Vec::new();
    for t in event.tags.iter().filter(|t| t.kind() == "p") {
        let slice = t.as_slice();
        let Some(pubkey_raw) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let mut parsed_roles: Vec<String> = Vec::new();
        let mut parsed_permissions: Vec<GroupAdminPermission> = Vec::new();
        for raw in slice.iter().skip(2) {
            let token = raw.trim();
            if token.is_empty() {
                continue;
            }
            if let Some(perm) = GroupAdminPermission::from_str(token) {
                if !parsed_permissions.contains(&perm) {
                    parsed_permissions.push(perm);
                }
            } else if !parsed_roles.iter().any(|r| r.eq_ignore_ascii_case(token)) {
                parsed_roles.push(token.to_string());
            }
        }

        if let Some(existing) = admins
            .iter_mut()
            .find(|a| a.pubkey.eq_ignore_ascii_case(pubkey_raw))
        {
            for r in parsed_roles {
                if !existing.roles.iter().any(|er| er.eq_ignore_ascii_case(&r)) {
                    existing.roles.push(r);
                }
            }
            for p in parsed_permissions {
                if !existing.permissions.contains(&p) {
                    existing.permissions.push(p);
                }
            }
            if existing.role.is_empty()
                && let Some(first) = existing.roles.first()
            {
                existing.role = first.clone();
            }
        } else {
            let primary_role = parsed_roles.first().cloned().unwrap_or_default();
            admins.push(GroupAdmin {
                pubkey: pubkey_raw.to_string(),
                role: primary_role,
                roles: parsed_roles,
                permissions: parsed_permissions,
            });
        }
    }
    admins
}

pub fn parse_group_roles(event: &NostrEvent) -> Vec<GroupRole> {
    if event.kind.as_u16() != KIND_GROUP_ROLES {
        return Vec::new();
    }
    event
        .tags
        .iter()
        .filter(|t| t.as_slice().first().map(String::as_str) == Some("role"))
        .filter_map(|t| {
            let slice = t.as_slice();
            let name = slice.get(1)?.to_string();
            let description = slice.get(2).map(|s| s.to_string());
            Some(GroupRole { name, description })
        })
        .collect()
}

pub fn parse_group_members(event: &NostrEvent) -> Vec<String> {
    if event.kind.as_u16() != KIND_GROUP_MEMBERS {
        return Vec::new();
    }
    event
        .tags
        .iter()
        .filter(|t| t.kind() == "p")
        .filter_map(|t| t.content().map(|s| s.to_string()))
        .collect()
}

pub fn parse_join_request(event: &NostrEvent) -> Option<JoinRequest> {
    if event.kind.as_u16() != KIND_JOIN_REQUEST {
        return None;
    }
    let group_id = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("h"))
        .and_then(|t| t.as_slice().get(1).cloned())?;
    let invite_code = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("code"))
        .and_then(|t| t.as_slice().get(1).cloned());
    Some(JoinRequest {
        id: event.id.to_hex(),
        group_id,
        author: event.pubkey.to_hex(),
        content: event.content.clone(),
        invite_code,
        created_at: event.created_at.as_secs(),
        event: event.clone(),
    })
}

/// Parse a NIP-7D thread root (`kind:11`), NIP-22 reply (`kind:1111`), or
/// legacy `kind:12` reply scoped to a group via `#h`.
pub fn parse_group_note(event: &NostrEvent) -> Option<GroupNote> {
    let kind = event.kind.as_u16();
    if kind != KIND_GROUP_NOTE && kind != KIND_NIP22_COMMENT && kind != KIND_GROUP_NOTE_REPLY {
        return None;
    }
    let group_id = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("h"))
        .and_then(|t| t.as_slice().get(1).cloned())?;
    let title = first_tag_value(&event.tags, "title");

    // NIP-22 uppercase `E` = root thread id, lowercase `e` = parent reply id
    let root_id = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("E"))
        .and_then(|t| t.as_slice().get(1).cloned())
        .or_else(|| {
            event
                .tags
                .iter()
                .find(|t| {
                    t.kind() == "e" && t.as_slice().get(3).map(String::as_str) == Some("root")
                })
                .and_then(|t| t.as_slice().get(1).cloned())
        });
    let reply_to = event
        .tags
        .iter()
        .find(|t| {
            t.kind() == "e"
                && (kind == KIND_NIP22_COMMENT
                    || t.as_slice().get(3).map(String::as_str) == Some("reply"))
        })
        .and_then(|t| t.as_slice().get(1).cloned());

    Some(GroupNote {
        id: event.id.to_hex(),
        group_id,
        author: event.pubkey.to_hex(),
        title,
        content: event.content.clone(),
        created_at: event.created_at.as_secs(),
        reply_to,
        root_id,
        reactions: HashMap::new(),
        event: event.clone(),
    })
}

fn has_tag(tags: &Tags, tag_name: &str) -> bool {
    tags.iter()
        .any(|t| t.as_slice().first().map(String::as_str) == Some(tag_name))
}

// ─── Filters ────────────────────────────────────────────────────────────────

pub fn all_groups_filter(relay_pk: Option<PublicKey>) -> Filter {
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_GROUP_METADATA))
        .limit(150);
    if let Some(pk) = relay_pk {
        filter = filter.author(pk);
    }
    filter
}

pub fn group_metadata_filter(group_id: &str, relay_pk: Option<PublicKey>) -> Filter {
    let mut filter = Filter::new()
        .kinds(vec![
            Kind::Custom(KIND_GROUP_METADATA),
            Kind::Custom(KIND_GROUP_ADMINS),
            Kind::Custom(KIND_GROUP_MEMBERS),
            Kind::Custom(KIND_GROUP_ROLES),
            Kind::Custom(KIND_GROUP_LIVEKIT),
            Kind::Custom(KIND_GROUP_PINNED),
        ])
        .identifier(group_id);
    if let Some(pk) = relay_pk {
        filter = filter.author(pk);
    }
    filter
}

pub fn group_messages_filter(group_id: &str, limit: usize, until: Option<u64>) -> Filter {
    let mut filter = Filter::new()
        .kinds(vec![
            Kind::Custom(KIND_CHAT_MESSAGE),
            Kind::Custom(KIND_CHAT_MESSAGE_ALT),
            Kind::Custom(KIND_POLL),
        ])
        .custom_tag(SingleLetterTag::from_char('h').unwrap(), group_id)
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    filter
}

/// Subscription filter for `#h`-tagged NIP-29 group messages, polls, threads,
/// NIP-22 comments, reactions, moderation actions, and zaps.
pub fn group_subscription_filter(group_id: &str) -> Filter {
    Filter::new()
        .kinds(vec![
            Kind::EventDeletion,
            Kind::Custom(7),
            Kind::Custom(KIND_CHAT_MESSAGE),
            Kind::Custom(KIND_CHAT_MESSAGE_ALT),
            Kind::Custom(KIND_POLL),
            Kind::Custom(KIND_GROUP_NOTE),
            Kind::Custom(KIND_NIP22_COMMENT),
            Kind::Custom(KIND_GROUP_NOTE_REPLY),
            Kind::Custom(KIND_PUT_USER),
            Kind::Custom(KIND_REMOVE_USER),
            Kind::Custom(KIND_EDIT_METADATA),
            Kind::Custom(KIND_DELETE_EVENT),
            Kind::Custom(KIND_PIN_EVENT),
            Kind::Custom(KIND_JOIN_REQUEST),
            Kind::Custom(KIND_LEAVE_REQUEST),
            Kind::Custom(KIND_ZAP_RECEIPT),
        ])
        .custom_tag(SingleLetterTag::from_char('h').unwrap(), group_id)
}

/// Subscription filter for `#d`-tagged NIP-29 relay-authored group state events
/// (`39000`–`39005`).
pub fn group_metadata_subscription_filter(
    group_id: &str,
    relay_pk: Option<PublicKey>,
) -> Filter {
    let mut filter = Filter::new()
        .kinds(vec![
            Kind::Custom(KIND_GROUP_METADATA),
            Kind::Custom(KIND_GROUP_ADMINS),
            Kind::Custom(KIND_GROUP_MEMBERS),
            Kind::Custom(KIND_GROUP_ROLES),
            Kind::Custom(KIND_GROUP_LIVEKIT),
            Kind::Custom(KIND_GROUP_PINNED),
        ])
        .identifier(group_id);
    if let Some(pk) = relay_pk {
        filter = filter.author(pk);
    }
    filter
}

#[cfg(test)]
mod parse_group_admins_tests {
    use super::*;

    fn admins_event(tags: &[&[&str]]) -> NostrEvent {
        let keys = nostr::key::Keys::generate();
        let tags: Vec<nostr::event::Tag> = tags
            .iter()
            .map(|t| nostr::event::Tag::parse(t.iter().copied()).unwrap())
            .collect();
        nostr::event::EventBuilder::new(Kind::Custom(KIND_GROUP_ADMINS), "")
            .tags(tags)
            .finalize(&keys)
            .unwrap()
    }

    const PK: &str = "63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a";

    #[test]
    fn role_is_read_from_index_two_and_grants_modern_admin_permissions() {
        let event = admins_event(&[&["p", PK, "admin"]]);
        let admins = parse_group_admins(&event);
        assert_eq!(admins.len(), 1);
        assert_eq!(admins[0].pubkey, PK);
        assert_eq!(admins[0].role, "admin");
        assert!(admins[0].permissions.is_empty());
        // Modern role-only admin tag grants full admin capabilities
        assert!(admin_entry_can(&admins, PK, GroupAdminPermission::EditMetadata));
        assert!(admin_entry_can(&admins, PK, GroupAdminPermission::CreateInvite));
    }

    #[test]
    fn explicit_permissions_restrict_capabilities_when_supplied() {
        let event = admins_event(&[&["p", PK, "moderator", "put-user", "remove-user", "bogus"]]);
        let admins = parse_group_admins(&event);
        assert_eq!(admins[0].role, "moderator");
        assert!(admin_entry_can(&admins, PK, GroupAdminPermission::AddUser));
        assert!(admin_entry_can(&admins, PK, GroupAdminPermission::RemoveUser));
        assert!(!admin_entry_can(&admins, PK, GroupAdminPermission::DeleteGroup));
    }

    #[test]
    fn roleless_single_permission_tag_does_not_escalate_to_super_admin() {
        let event = admins_event(&[&["p", PK, "delete-event"]]);
        let admins = parse_group_admins(&event);
        assert_eq!(admins.len(), 1);
        assert!(admins[0].roles.is_empty());
        assert_eq!(admins[0].permissions, vec![GroupAdminPermission::DeleteEvent]);
        assert!(admin_entry_can(&admins, PK, GroupAdminPermission::DeleteEvent));
        for forbidden in [
            GroupAdminPermission::AddUser,
            GroupAdminPermission::RemoveUser,
            GroupAdminPermission::EditMetadata,
            GroupAdminPermission::AddPermission,
            GroupAdminPermission::RemovePermission,
            GroupAdminPermission::EditGroupStatus,
            GroupAdminPermission::DeleteGroup,
            GroupAdminPermission::CreateInvite,
        ] {
            assert!(
                !admin_entry_can(&admins, PK, forbidden.clone()),
                "single-permission delete-event tag must not grant {forbidden:?}"
            );
        }
    }

    #[test]
    fn roleless_multi_permission_tag_parses_all_permissions_from_index_two() {
        let event = admins_event(&[&["p", PK, "put-user", "remove-user"]]);
        let admins = parse_group_admins(&event);
        assert_eq!(admins.len(), 1);
        assert!(admins[0].roles.is_empty());
        assert_eq!(
            admins[0].permissions,
            vec![GroupAdminPermission::AddUser, GroupAdminPermission::RemoveUser]
        );
        assert!(admin_entry_can(&admins, PK, GroupAdminPermission::AddUser));
        assert!(admin_entry_can(&admins, PK, GroupAdminPermission::RemoveUser));
        assert!(!admin_entry_can(&admins, PK, GroupAdminPermission::DeleteEvent));
        assert!(!admin_entry_can(&admins, PK, GroupAdminPermission::DeleteGroup));
        assert!(!admin_entry_can(&admins, PK, GroupAdminPermission::EditMetadata));
        assert!(!admin_entry_can(&admins, PK, GroupAdminPermission::AddPermission));
        assert!(!admin_entry_can(&admins, PK, GroupAdminPermission::RemovePermission));
    }

    #[test]
    fn custom_unknown_roles_fail_closed_without_explicit_permissions() {
        let unknown_ev = admins_event(&[&["p", PK, "helper"]]);
        let unknown_admins = parse_group_admins(&unknown_ev);
        assert_eq!(unknown_admins[0].role, "helper");
        for perm in [
            GroupAdminPermission::AddUser,
            GroupAdminPermission::RemoveUser,
            GroupAdminPermission::EditMetadata,
            GroupAdminPermission::AddPermission,
            GroupAdminPermission::RemovePermission,
            GroupAdminPermission::DeleteEvent,
            GroupAdminPermission::EditGroupStatus,
            GroupAdminPermission::DeleteGroup,
            GroupAdminPermission::CreateInvite,
        ] {
            assert!(
                !admin_entry_can(&unknown_admins, PK, perm.clone()),
                "unknown custom role must not imply {perm:?}"
            );
        }

        // Combining a standard role with a custom title must not escalate beyond the standard role.
        let combined_ev = admins_event(&[&["p", PK, "moderator", "community-lead"]]);
        let combined_admins = parse_group_admins(&combined_ev);
        assert!(admin_entry_can(&combined_admins, PK, GroupAdminPermission::AddUser));
        assert!(admin_entry_can(&combined_admins, PK, GroupAdminPermission::DeleteEvent));
        assert!(!admin_entry_can(&combined_admins, PK, GroupAdminPermission::DeleteGroup));
        assert!(!admin_entry_can(&combined_admins, PK, GroupAdminPermission::EditMetadata));
        assert!(!admin_entry_can(&combined_admins, PK, GroupAdminPermission::AddPermission));
        assert!(!admin_entry_can(&combined_admins, PK, GroupAdminPermission::RemovePermission));

        // Custom role WITH explicit permissions honors only the explicit permissions.
        let custom_explicit_ev = admins_event(&[&["p", PK, "helper", "delete-event"]]);
        let custom_explicit = parse_group_admins(&custom_explicit_ev);
        assert!(admin_entry_can(&custom_explicit, PK, GroupAdminPermission::DeleteEvent));
        assert!(!admin_entry_can(&custom_explicit, PK, GroupAdminPermission::DeleteGroup));

        // Standard full-admin roles and bare `["p", pk]` remain full admins.
        for role_tag in [
            &["p", PK][..],
            &["p", PK, "admin"][..],
            &["p", PK, "founder"][..],
            &["p", PK, "owner"][..],
        ] {
            let ev = admins_event(&[role_tag]);
            let adms = parse_group_admins(&ev);
            assert!(admin_entry_can(&adms, PK, GroupAdminPermission::DeleteGroup));
            assert!(admin_entry_can(&adms, PK, GroupAdminPermission::RemovePermission));
        }
    }

    #[test]
    fn parses_group_metadata_subgroups_banner_and_pins() {
        let keys = nostr::key::Keys::generate();
        let meta_ev = EventBuilder::new(Kind::Custom(KIND_GROUP_METADATA), "")
            .tags(vec![
                Tag::parse(["d", "dev-rust"]).unwrap(),
                Tag::parse(["name", "Rust Subgroup"]).unwrap(),
                Tag::parse(["banner", "https://example.com/banner.jpg"]).unwrap(),
                Tag::parse(["parent", "dev-root"]).unwrap(),
                Tag::parse(["child", "dev-wasm"]).unwrap(),
                Tag::parse(["livekit"]).unwrap(),
                Tag::parse(["supported-kinds", "9", "11", "1068"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();
        let g = parse_group_metadata(&meta_ev, "wss://groups.example/").unwrap();
        assert_eq!(g.relay_url, "wss://groups.example");
        assert_eq!(g.banner.as_deref(), Some("https://example.com/banner.jpg"));
        assert_eq!(g.parent_id.as_deref(), Some("dev-root"));
        assert_eq!(g.child_ids, vec!["dev-wasm".to_string()]);
        assert!(g.has_livekit);
        assert_eq!(g.supported_kinds, Some(vec![9, 11, 1068]));

        // NIP-29 underscore `supported_kinds` tag, explicit empty (AV-only), and absent tag.
        let spec_ev = EventBuilder::new(Kind::Custom(KIND_GROUP_METADATA), "")
            .tags(vec![
                Tag::parse(["d", "spec-kinds"]).unwrap(),
                Tag::parse(["supported_kinds", "9", "1068"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();
        let g_spec = parse_group_metadata(&spec_ev, "WSS://GROUPS.EXAMPLE/").unwrap();
        assert_eq!(g_spec.relay_url, "wss://groups.example");
        assert_eq!(g_spec.supported_kinds, Some(vec![9, 1068]));

        let av_only_ev = EventBuilder::new(Kind::Custom(KIND_GROUP_METADATA), "")
            .tags(vec![
                Tag::parse(["d", "av-room"]).unwrap(),
                Tag::parse(["livekit"]).unwrap(),
                Tag::parse(["supported_kinds"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();
        let g_av = parse_group_metadata(&av_only_ev, "wss://groups.example").unwrap();
        assert_eq!(g_av.supported_kinds, Some(Vec::new()));

        let default_ev = EventBuilder::new(Kind::Custom(KIND_GROUP_METADATA), "")
            .tags(vec![Tag::parse(["d", "unrestricted"]).unwrap()])
            .finalize(&keys)
            .unwrap();
        let g_default = parse_group_metadata(&default_ev, "wss://groups.example").unwrap();
        assert_eq!(g_default.supported_kinds, None);

        // Multi-role `kind:39001` parsing and fine-grained capability checks.
        let multi_ev = admins_event(&[&["p", PK, "moderator", "editor"]]);
        let multi_admins = parse_group_admins(&multi_ev);
        assert_eq!(multi_admins.len(), 1);
        assert_eq!(multi_admins[0].role, "moderator");
        assert_eq!(
            multi_admins[0].roles,
            vec!["moderator".to_string(), "editor".to_string()]
        );
        assert!(admin_entry_can(&multi_admins, PK, GroupAdminPermission::DeleteEvent));
        assert!(admin_entry_can(&multi_admins, PK, GroupAdminPermission::EditMetadata));
        assert!(!admin_entry_can(&multi_admins, PK, GroupAdminPermission::DeleteGroup));
        assert!(!admin_entry_can(&multi_admins, PK, GroupAdminPermission::EditGroupStatus));

        // Relay URL normalization produces consistent keys.
        assert_eq!(
            group_id_from_parts("WSS://Groups.Example/", "rust"),
            group_id_from_parts("wss://groups.example", "rust")
        );

        let pin_ev = EventBuilder::new(Kind::Custom(KIND_GROUP_PINNED), "")
            .tags(vec![
                Tag::parse(["d", "dev-rust"]).unwrap(),
                Tag::parse(["e", "deadbeef", "wss://groups.example"]).unwrap(),
                Tag::parse(["a", "30023:abc:rules"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();
        let pins = parse_group_pins(&pin_ev);
        assert_eq!(pins.len(), 2);
        assert_eq!(pins[0].event_id(), Some("deadbeef"));
        assert!(matches!(pins[1], GroupPin::Address { .. }));
    }

    #[test]
    fn parse_group_live_presence_reads_spec_participant_tags_not_p_tags() {
        let keys = nostr::key::Keys::generate();
        let pk2 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let ignored_p = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let ev = EventBuilder::new(Kind::Custom(KIND_GROUP_LIVEKIT), "")
            .tags(vec![
                Tag::parse(["d", "dev-rust"]).unwrap(),
                Tag::parse(["participant", PK]).unwrap(),
                Tag::parse(["participant", &PK.to_ascii_uppercase()]).unwrap(),
                Tag::parse(["participant", pk2]).unwrap(),
                Tag::parse(["p", ignored_p]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();
        let presence = parse_group_live_presence(&ev);
        assert_eq!(presence.participants, vec![PK.to_string(), pk2.to_string()]);
    }

    #[test]
    fn share_invite_uri_percent_encodes_invite_code() {
        let keys = nostr::key::Keys::generate();
        let meta_ev = EventBuilder::new(Kind::Custom(KIND_GROUP_METADATA), "")
            .tags(vec![Tag::parse(["d", "dev-rust"]).unwrap()])
            .finalize(&keys)
            .unwrap();
        let group = parse_group_metadata(&meta_ev, "wss://groups.example").unwrap();
        let uri = share_invite_uri(&group, "a+b&c=d/e?f#g h").expect("should build invite uri");
        assert!(uri.starts_with("nostr:naddr1"));
        assert!(uri.ends_with("?invite=a%2Bb%26c%3Dd%2Fe%3Ff%23g%20h"));
    }
}
