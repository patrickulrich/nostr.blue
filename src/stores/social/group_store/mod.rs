mod fetch;
mod publish;

pub use fetch::*;
pub use publish::*;

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::utils::event::{first_tag_value};
use crate::utils::format::truncate_pubkey;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};

pub const KIND_GROUP_METADATA: u16 = 39000;
pub const KIND_GROUP_ADMINS: u16 = 39001;
pub const KIND_GROUP_MEMBERS: u16 = 39002;
pub const KIND_GROUP_ROLES: u16 = 39003;
pub const KIND_PUT_USER: u16 = 9000;
pub const KIND_REMOVE_USER: u16 = 9001;
pub const KIND_EDIT_METADATA: u16 = 9002;
pub const KIND_ADD_PERMISSION: u16 = 9003;
pub const KIND_REMOVE_PERMISSION: u16 = 9004;
pub const KIND_DELETE_EVENT: u16 = 9005;
pub const KIND_CREATE_GROUP: u16 = 9007;
pub const KIND_DELETE_GROUP: u16 = 9008;
pub const KIND_CREATE_INVITE: u16 = 9009;
pub const KIND_JOIN_REQUEST: u16 = 9021;
pub const KIND_LEAVE_REQUEST: u16 = 9022;
pub const KIND_CHAT_MESSAGE: u16 = 9;
pub const KIND_CHAT_MESSAGE_ALT: u16 = 10;
pub const KIND_GROUP_NOTE: u16 = 11;
pub const KIND_GROUP_NOTE_REPLY: u16 = 12;
pub const KIND_ZAP_RECEIPT: u16 = 9735;
pub const KIND_USER_GROUPS_LIST: u16 = 10009;

pub const RECOMMENDED_GROUP_RELAYS: &[&str] = &[
    "wss://groups.0xchat.com",
    "wss://relay.highlighter.com",
    "wss://relay.groups.nip29.com",
];

const GROUP_CACHE_SIZE: usize = 200;
const MESSAGE_CACHE_SIZE: usize = 1000;

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub id: String,
    pub relay_url: String,
    pub name: Option<String>,
    pub about: Option<String>,
    pub picture: Option<String>,
    pub is_private: bool,
    pub is_restricted: bool,
    pub is_hidden: bool,
    pub is_closed: bool,
    pub created_at: u64,
    pub event: Option<NostrEvent>,
    /// True when the relay's NIP-11 signing key (`self` or `pubkey`) was fetched
    /// and matched the kind-39000 event's author; false when NIP-11 could not be
    /// fetched (e.g. missing CORS headers on Web).
    pub relay_verified: bool,
}


/// The link that opens this group in a Nostr app: a NIP-19 coordinate of its
/// kind-39000 create event, with the relay. `None` without the event or a
/// parsable relay URL.
pub fn share_uri(group: &Group) -> Option<String> {
    let relay_pk = group.event.as_ref().map(|event| event.pubkey)?;
    let coordinate = Coordinate::new(Kind::Custom(39000), relay_pk).identifier(&group.id);
    let relay_url = RelayUrl::parse(&group.relay_url).ok()?;
    let naddr = nostr::nips::nip19::Nip19Coordinate::new(coordinate, vec![relay_url])
        .to_bech32()
        .ok()?;
    Some(format!("nostr:{naddr}"))
}

#[derive(Clone, Debug, PartialEq)]
pub enum SystemMessageType {
    UserJoined { pubkey: String },
    UserLeft { pubkey: String },
    #[expect(dead_code)]
    StatusChanged { by: String, details: String },
    MessageDeleted { by: String },
    #[expect(dead_code)]
    GroupDeleted { by: String },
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
    pub permissions: Vec<GroupAdminPermission>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GroupRole {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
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
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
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

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AddUser => "add-user",
            Self::RemoveUser => "remove-user",
            Self::EditMetadata => "edit-metadata",
            Self::AddPermission => "add-permission",
            Self::RemovePermission => "remove-permission",
            Self::DeleteEvent => "delete-event",
            Self::EditGroupStatus => "edit-group-status",
            Self::DeleteGroup => "delete-group",
            Self::CreateInvite => "create-invite",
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

static GROUP_PINNED_CACHE: GlobalEntityStore<String, Vec<String>> =
    Global::new(|| EntityMap::new(GROUP_CACHE_SIZE));

static GROUP_NOTES_CACHE: LazyLock<Mutex<LruCache<String, GroupNote>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(200).unwrap())));

/// Reset the account-scoped group state (logout): the membership cache, the
/// muted-groups list, the pinned-groups cache and the initialized flag, so the
/// next account re-initializes instead of reading this account's lists. The
/// group-content caches (admins, roles, notes, ...) are keyed by group and
/// stay.
pub fn reset_account_state() {
    GROUP_MEMBERSHIP_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    if dioxus_core::Runtime::try_current().is_some() {
        MUTED_GROUPS.write().clear();
        GROUP_PINNED_CACHE.resolve().clear_entries();
        *GROUP_INITIALIZED.write() = false;
    }
}

/// Hooks for the `account_reset` registry contract test: seed every signal
/// the reset clears, and report whether all are back to their logged-out
/// value.
#[cfg(test)]
pub(crate) mod account_reset_test_hooks {
    use super::*;

    pub(crate) fn seed() {
        let group = "wss://groups.example'abc";
        GROUP_MEMBERSHIP_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(group.to_string(), GroupMembershipStatus::Member);
        MUTED_GROUPS.write().insert(group.to_string());
        GROUP_PINNED_CACHE
            .resolve()
            .insert_entry(group.to_string(), vec!["note-id".to_string()]);
        *GROUP_INITIALIZED.write() = true;
    }

    pub(crate) fn is_cleared() -> bool {
        GROUP_MEMBERSHIP_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
            && MUTED_GROUPS.read().is_empty()
            && GROUP_PINNED_CACHE.resolve().snapshot_entries().is_empty()
            && !*GROUP_INITIALIZED.read()
    }
}

pub fn encode_relay_url(url: &str) -> String {
    URL_SAFE_NO_PAD.encode(url.as_bytes())
}

pub fn decode_relay_url(encoded: &str) -> std::result::Result<String, String> {
    URL_SAFE_NO_PAD
        .decode(encoded.as_bytes())
        .map(|bytes| String::from_utf8_lossy(&bytes).to_string())
        .map_err(|e| format!("Invalid relay URL encoding: {}", e))
}

pub fn group_id_from_parts(relay_url: &str, group_id: &str) -> String {
    format!("{}'{}", relay_url, group_id)
}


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

pub fn cache_admins(relay_url: &str, group_id: &str, admins: Vec<GroupAdmin>) {
    if dioxus_core::Runtime::try_current().is_some() {
        let key = group_id_from_parts(relay_url, group_id);
        GROUP_ADMINS_CACHE.resolve().insert_entry(key, admins);
    }
}

pub fn get_cached_admins(relay_url: &str, group_id: &str) -> Vec<GroupAdmin> {
    if dioxus_core::Runtime::try_current().is_none() {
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
    admins.iter().any(|a| a.pubkey == user_pubkey)
}

pub fn get_admin_permissions(
    relay_url: &str,
    group_id: &str,
    user_pubkey: &str,
) -> Vec<GroupAdminPermission> {
    let admins = get_cached_admins(relay_url, group_id);
    admins
        .iter()
        .find(|a| a.pubkey == user_pubkey)
        .map(|a| a.permissions.clone())
        .unwrap_or_default()
}

pub fn track_previous_event(relay_url: &str, group_id: &str, event_id: &str) {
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
                .map(|id| id[..8.min(id.len())].to_string())
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_group_metadata(event: &NostrEvent, relay_url: &str) -> Option<Group> {
    if event.kind.as_u16() != KIND_GROUP_METADATA {
        return None;
    }
    let id = event
        .tags
        .iter()
        .find(|t| {
            t.kind() == "d"
        })
        .and_then(|t| t.content())
        .map(|s| s.to_string())?;
    let name = first_tag_value(&event.tags, "name");
    let about = first_tag_value(&event.tags, "about");
    let picture = first_tag_value(&event.tags, "picture");
    let is_private = has_tag(&event.tags, "private");
    let is_restricted = has_tag(&event.tags, "restricted");
    let is_hidden = has_tag(&event.tags, "hidden");
    let is_closed = has_tag(&event.tags, "closed");
    Some(Group {
        id,
        relay_url: relay_url.to_string(),
        name,
        about,
        picture,
        is_private,
        is_restricted,
        is_hidden,
        is_closed,
        created_at: event.created_at.as_secs(),
        event: Some(event.clone()),
        relay_verified: false,
    })
}

pub fn parse_group_message(event: &NostrEvent) -> Option<GroupMessage> {
    let kind = event.kind.as_u16();
    if kind != KIND_CHAT_MESSAGE && kind != KIND_CHAT_MESSAGE_ALT {
        return None;
    }
    let group_id = event
        .tags
        .iter()
        .find(|t| {
            let slice = t.as_slice();
            slice.first().map(|s| s.as_str()) == Some("h")
        })
        .and_then(|t| t.as_slice().get(1).cloned())?;
    let reply_to = event
        .tags
        .iter()
        .find(|t| {
            let slice = t.as_slice();
            slice.first().map(|s| s.as_str()) == Some("q")
        })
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

/// Parse the group-admin list (kind 39001).
///
/// Current NIP-29 shape: `["p", <pubkey>, <role>, ...<permissions>]` — the
/// same shape `publish::set_user_role` emits. The role sits at index 2 and
/// permissions follow from index 3 (the reader previously skipped index 2,
/// so a plain role was dropped and roles were misread as permissions).
pub fn parse_group_admins(event: &NostrEvent) -> Vec<GroupAdmin> {
    if event.kind.as_u16() != KIND_GROUP_ADMINS {
        return Vec::new();
    }
    event
        .tags
        .iter()
        .filter(|t| t.kind() == "p")
        .filter_map(|t| {
            let slice = t.as_slice();
            let pubkey = slice.get(1)?.to_string();
            let role = slice.get(2).map(|s| s.to_string()).unwrap_or_default();
            let permissions: Vec<GroupAdminPermission> = slice
                .iter()
                .skip(3)
                .filter_map(|s| GroupAdminPermission::from_str(s))
                .collect();
            Some(GroupAdmin {
                pubkey,
                role,
                permissions,
            })
        })
        .collect()
}

pub fn parse_group_roles(event: &NostrEvent) -> Vec<GroupRole> {
    if event.kind.as_u16() != KIND_GROUP_ROLES {
        return Vec::new();
    }
    event
        .tags
        .iter()
        .filter(|t| {
            let s = t.as_slice();
            s.first().map(|k| k.as_str()) == Some("role")
        })
        .filter_map(|t| {
            let slice = t.as_slice();
            let name = slice.get(1)?.to_string();
            let description = slice.get(2).map(|s| s.to_string());
            Some(GroupRole { name, description })
        })
        .collect()
}

pub fn cache_roles(relay_url: &str, group_id: &str, roles: Vec<GroupRole>) {
    if dioxus_core::Runtime::try_current().is_some() {
        let key = group_id_from_parts(relay_url, group_id);
        GROUP_ROLES_CACHE.resolve().insert_entry(key, roles);
    }
}

pub fn get_cached_roles(relay_url: &str, group_id: &str) -> Vec<GroupRole> {
    if dioxus_core::Runtime::try_current().is_none() {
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

pub fn get_cached_join_requests(relay_url: &str, group_id: &str) -> Vec<JoinRequest> {
    let key = group_id_from_parts(relay_url, group_id);
    GROUP_JOIN_REQUESTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
        .unwrap_or_default()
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
    let mut muted = MUTED_GROUPS.write();
    if muted.contains(&key) {
        muted.remove(&key);
    } else {
        muted.insert(key);
    }
}

pub fn cache_pinned(relay_url: &str, group_id: &str, pinned: Vec<String>) {
    if dioxus_core::Runtime::try_current().is_some() {
        let key = group_id_from_parts(relay_url, group_id);
        GROUP_PINNED_CACHE.resolve().insert_entry(key, pinned);
    }
}

pub fn get_cached_pinned(relay_url: &str, group_id: &str) -> Vec<String> {
    if dioxus_core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    let key = group_id_from_parts(relay_url, group_id);
    GROUP_PINNED_CACHE
        .resolve()
        .get_tracked(&key)
        .unwrap_or_default()
}

pub fn toggle_pin_message(relay_url: &str, group_id: &str, event_id: &str) {
    let mut pinned = get_cached_pinned(relay_url, group_id);
    if pinned.contains(&event_id.to_string()) {
        pinned.retain(|id| id != event_id);
    } else {
        pinned.push(event_id.to_string());
    }
    cache_pinned(relay_url, group_id, pinned);
}

pub fn is_pinned(relay_url: &str, group_id: &str, event_id: &str) -> bool {
    get_cached_pinned(relay_url, group_id).contains(&event_id.to_string())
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
        .find(|t| {
            let slice = t.as_slice();
            slice.first().map(|s| s.as_str()) == Some("h")
        })
        .and_then(|t| t.as_slice().get(1).cloned())?;
    let invite_code = event
        .tags
        .iter()
        .find(|t| {
            let slice = t.as_slice();
            slice.first().map(|s| s.as_str()) == Some("code")
        })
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

pub fn parse_group_note(event: &NostrEvent) -> Option<GroupNote> {
    let kind = event.kind.as_u16();
    if kind != KIND_GROUP_NOTE && kind != KIND_GROUP_NOTE_REPLY {
        return None;
    }
    let group_id = event
        .tags
        .iter()
        .find(|t| {
            let slice = t.as_slice();
            slice.first().map(|s| s.as_str()) == Some("h")
        })
        .and_then(|t| t.as_slice().get(1).cloned())?;
    let reply_to = event
        .tags
        .iter()
        .find(|t| t.kind() == "e" && {
            t.as_slice().get(3).map(|s| s == "reply").unwrap_or(false)
        })
        .and_then(|t| t.as_slice().get(1).cloned());
    let root_id = event
        .tags
        .iter()
        .find(|t| t.kind() == "e" && {
            t.as_slice().get(3).map(|s| s == "root").unwrap_or(false)
        })
        .and_then(|t| t.as_slice().get(1).cloned());
    Some(GroupNote {
        id: event.id.to_hex(),
        group_id,
        author: event.pubkey.to_hex(),
        content: event.content.clone(),
        created_at: event.created_at.as_secs(),
        reply_to,
        root_id,
        reactions: HashMap::new(),
        event: event.clone(),
    })
}

fn has_tag(tags: &Tags, tag_name: &str) -> bool {
    tags.iter().any(|t| {
        let slice = t.as_slice();
        slice.first().map(|s| s.as_str()) == Some(tag_name)
    })
}

pub fn all_groups_filter(relay_pk: Option<PublicKey>) -> Filter {
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_GROUP_METADATA))
        .limit(100);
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
        ])
        .custom_tag(SingleLetterTag::from_char('h').unwrap(), group_id)
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    filter
}

/// Subscription filter for `#h`-tagged NIP-29 group messages, notes, reactions,
/// moderation actions, and zaps. Relay-authored metadata (`39000`–`39003`) uses
/// `#d` tags per NIP-29 and is subscribed via [`group_metadata_subscription_filter`].
pub fn group_subscription_filter(group_id: &str) -> Filter {
    Filter::new()
        .kinds(vec![
            Kind::Custom(7),
            Kind::Custom(KIND_CHAT_MESSAGE),
            Kind::Custom(KIND_CHAT_MESSAGE_ALT),
            Kind::Custom(KIND_GROUP_NOTE),
            Kind::Custom(KIND_GROUP_NOTE_REPLY),
            Kind::Custom(KIND_PUT_USER),
            Kind::Custom(KIND_REMOVE_USER),
            Kind::Custom(KIND_EDIT_METADATA),
            Kind::Custom(KIND_DELETE_EVENT),
            Kind::Custom(KIND_JOIN_REQUEST),
            Kind::Custom(KIND_LEAVE_REQUEST),
            Kind::Custom(KIND_ZAP_RECEIPT),
        ])
        .custom_tag(SingleLetterTag::from_char('h').unwrap(), group_id)
        .limit(0)
}

/// Subscription filter for `#d`-tagged NIP-29 relay-authored group state events
/// (`39000` metadata, `39001` admins, `39002` members, `39003` roles).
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
        ])
        .identifier(group_id)
        .limit(0);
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
    fn role_is_read_from_index_two() {
        // `["p", pk, "ceo"]`: a bare role with no permissions.
        let event = admins_event(&[&["p", PK, "ceo"]]);
        let admins = parse_group_admins(&event);
        assert_eq!(admins.len(), 1);
        assert_eq!(admins[0].pubkey, PK);
        assert_eq!(admins[0].role, "ceo");
        assert!(admins[0].permissions.is_empty());
    }

    #[test]
    fn permissions_follow_the_role_from_index_three() {
        let event = admins_event(&[&["p", PK, "moderator", "put-user", "remove-user", "bogus"]]);
        let admins = parse_group_admins(&event);
        assert_eq!(admins[0].role, "moderator");
        assert_eq!(
            admins[0].permissions,
            vec![
                GroupAdminPermission::AddUser,
                GroupAdminPermission::RemoveUser
            ]
        );
    }

    #[test]
    fn bare_pubkey_tag_and_other_kinds_are_handled() {
        let event = admins_event(&[&["p", PK], &["d", "group-id"]]);
        let admins = parse_group_admins(&event);
        assert_eq!(admins.len(), 1);
        assert_eq!(admins[0].role, "");
        assert!(admins[0].permissions.is_empty());

        let other = nostr::event::EventBuilder::new(Kind::Custom(KIND_GROUP_ADMINS + 1), "")
            .tags(vec![nostr::event::Tag::parse(["p", PK, "admin"]).unwrap()])
            .finalize(&nostr::key::Keys::generate())
            .unwrap();
        assert!(parse_group_admins(&other).is_empty());
    }
}
