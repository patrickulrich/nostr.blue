pub mod emoji_store;
pub mod i18n;
pub mod incoming_share;
pub mod mention_mru;
pub mod notices;
pub mod online_status;
pub mod settings_store;
pub mod sync_store;
pub mod theme_store;

pub mod sidebar_store {
    pub use crate::prefs_types::Nip78LoadState;
}

use dioxus::prelude::{GlobalSignal, Signal};
use std::collections::HashMap;
use std::sync::Mutex;

/// One-shot creation intent dispatched by the global `+` launcher when a
/// create action opens an in-hub modal or composer panel instead of navigating
/// to a dedicated composer route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreateModalIntent {
    List,
    Place,
    Attestation,
    WebBookmark,
    DirectMessage,
}

/// Pending one-shot create-modal intent consumed by the owning hub route.
pub static PENDING_CREATE_MODAL: GlobalSignal<Option<CreateModalIntent>> = Signal::global(|| None);

/// True while a full-screen Video / Verts viewer owns the top chrome header.
pub static VIDEO_CUSTOM_HEADER_ACTIVE: GlobalSignal<bool> = Signal::global(|| false);

/// True while the Verts mobile sheet overlay is open (closed first on Escape / Android Back).
pub static VERTS_OVERLAY_OPEN: GlobalSignal<bool> = Signal::global(|| false);

/// One-shot NIP-29 group `?invite=<code>` captured from cold-boot URLs or
/// Android/Desktop/in-app deep links before `Router::<Route>` drops query
/// parameters on `Route::AddressViewer` (`#[route("/:address")]`).
/// Stored as `(normalized_address, invite_code)`.
static PENDING_GROUP_INVITE: Mutex<Option<(String, String)>> = Mutex::new(None);

/// Raw cold-boot `(pathname, parsed_query_params)` captured BEFORE
/// `Router::<Route>` mounts on Web so percent-encoded `%26`/`%3D` query
/// parameters (e.g. `/wallet?uri=...`, `/open?uri=...`, `/share-target?...`)
/// are recovered without `dioxus-router` 0.7's premature query truncation.
static INITIAL_RAW_QUERY_PARAMS: Mutex<Option<(String, HashMap<String, String>)>> =
    Mutex::new(None);

fn normalize_invite_address_key(address: &str) -> String {
    let trimmed = address.trim().trim_start_matches('/').trim_end_matches('/');
    let stripped = nostrblue_protocol::deep_links::without_any_nostr_scheme(trimmed);
    stripped
        .split(['?', '#'])
        .next()
        .unwrap_or(stripped)
        .to_ascii_lowercase()
}

/// Stash a one-shot NIP-29 group invite code for `address`.
pub fn set_pending_group_invite(address: &str, invite_code: String) {
    let key = normalize_invite_address_key(address);
    if key.is_empty() || invite_code.trim().is_empty() {
        return;
    }
    *PENDING_GROUP_INVITE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some((key, invite_code.trim().to_string()));
}

/// Consume a pending NIP-29 group invite code if it matches `address`.
pub fn take_pending_group_invite(address: &str) -> Option<String> {
    let key = normalize_invite_address_key(address);
    let mut guard = PENDING_GROUP_INVITE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let matches = guard.as_ref().is_some_and(|(stored, _)| stored == &key);
    if matches {
        guard.take().map(|(_, code)| code)
    } else {
        None
    }
}

/// Clear any pending group invite on logout / account reset.
pub fn clear_pending_group_invite() {
    *PENDING_GROUP_INVITE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
}

/// Capture raw cold-boot `(pathname, raw_search)` before `Router::<Route>`
/// mounts. Also extracts `?invite=<code>` into [`PENDING_GROUP_INVITE`] for
/// root-level NIP-19 address paths.
pub fn capture_initial_location_query(pathname: &str, raw_search: &str) {
    let clean_path = pathname.trim_end_matches('/');
    let normalized_path = if clean_path.is_empty() { "/" } else { clean_path };
    let params = nostrblue_protocol::deep_links::parse_raw_query_string(raw_search);
    if params.is_empty() {
        return;
    }
    if let Some(invite) = params.get("invite") {
        let seg = normalized_path.strip_prefix('/').unwrap_or(normalized_path);
        if !seg.is_empty() && !seg.contains('/') && !invite.trim().is_empty() {
            set_pending_group_invite(seg, invite.clone());
        }
    }
    *INITIAL_RAW_QUERY_PARAMS
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some((normalized_path.to_string(), params));
}

/// Consume a single raw cold-boot query parameter for one of `expected_paths`
/// (e.g. `&["/share", "/share-target"]`), decoding any `b64u:` wrapper.
pub fn take_initial_raw_query_param(expected_paths: &[&str], key: &str) -> Option<String> {
    let mut guard = INITIAL_RAW_QUERY_PARAMS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (stored_path, map) = guard.as_mut()?;
    if !expected_paths
        .iter()
        .any(|p| stored_path.eq_ignore_ascii_case(p))
    {
        return None;
    }
    let val = map.remove(key);
    if map.is_empty() {
        *guard = None;
    }
    val.map(|v| nostrblue_protocol::deep_links::decode_router_query_param(&v))
}

/// Decode a query parameter received via `dioxus-router`, recovering the exact
/// uncorrupted cold-boot raw parameter when available for `expected_paths`.
pub fn resolve_router_query_param(
    expected_paths: &[&str],
    key: &str,
    router_value: Option<String>,
) -> Option<String> {
    if let Some(raw) = take_initial_raw_query_param(expected_paths, key)
        && !raw.is_empty()
    {
        return Some(raw);
    }
    router_value.map(|v| nostrblue_protocol::deep_links::decode_router_query_param(&v))
}
