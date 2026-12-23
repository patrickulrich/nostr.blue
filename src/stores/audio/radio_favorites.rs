//! Station favorites (kind 30078) — WaveFunc interop shape.
//!
//! Each user keeps one or more favorites lists as addressable kind 30078 events
//! with `l` = `wavefunc_user_favourite_list`, plain `["a", "31237:pubkey:d"]`
//! entry tags (WaveFunc reads only `tag[1]` — no relay/petname/added_at),
//! a `name` tag, and a content JSON `{name}`. The default list ("My Favorite
//! Stations") is auto-created on the first favorite.
//!
//! Loading goes through dual-path radio fetching (`nostr_client::fetch_radio_events`,
//! querying `GOSSIP`-only `wss://relay.wavefunc.live` in parallel with the `READ`
//! pool), filtering out NIP-09 `kind 5` deleted lists. Publishing goes through
//! `publish_queue` targeting `radio_publish_target_relays()` (user write relays
//! plus `wss://relay.wavefunc.live`) with `ALLOW_WRITE_FALLBACK = "1"`. Edits
//! apply as verified deltas via `publish_verified_replaceable_with_options`,
//! attaching `#l: wavefunc_user_favourite_list` and probing the radio relay so
//! WaveFunc-created lists never fail base verification.
//!
//! # Load lifecycle
//!
//! Loaded lazily on demand from `/radio` and `RadioViewer` (inside detached
//! `spawn_forever_catch_unwind` once `HAS_SIGNER` is ready) so non-radio logins
//! never open an unused specialty WebSocket:
//!
//! - Concurrent callers coalesce on `LOAD_LOCK`: at most one fetch runs and
//!   the rest observe its result.
//! - Cancel-safe via `LoadingGuard`: a dropped future demotes `Loading` back to
//!   `Idle` instead of stranding the latch.
//! - Client-rebuild aware via `nostr_client::fetch_radio_events`.

use crate::stores::nostr_client;
use crate::stores::replaceable_publish::{
    publish_verified_replaceable_with_options, wait_for_delivery, ListMutation,
    ReplaceablePublishOptions,
};
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::Duration;

/// `l` tag label identifying the WaveFunc favorites list
pub const FAVORITES_LIST_LABEL: &str = "wavefunc_user_favourite_list";
/// Default list name (WaveFunc parity)
const DEFAULT_LIST_NAME: &str = "My Favorite Stations";

/// Load lifecycle for the favorites list.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum RadioFavoritesStatus {
    /// No completed load: never attempted, or a previous attempt was
    /// cancelled mid-flight (see `LoadingGuard`).
    #[default]
    Idle,
    /// A load is in flight.
    Loading,
    /// Load completed — "no list exists on relays" counts, so the first
    /// favorite may safely publish a fresh list.
    Loaded,
    /// The fetch failed; retried by the next `load()` call. The string is
    /// the failure reason (for logs/UI).
    Failed(String),
}

impl RadioFavoritesStatus {
    /// Whether a load has completed successfully.
    pub fn is_loaded(&self) -> bool {
        matches!(self, Self::Loaded)
    }
}

/// One user-owned favorites list (`kind 30078`, `#l: wavefunc_user_favourite_list`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RadioFavoritesList {
    pub coordinate: String,
    pub d_tag: String,
    pub name: String,
    pub created_at: u64,
    pub stations: HashSet<String>,
}

/// Favorites list state
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RadioFavoritesState {
    /// Load lifecycle (replaces the old `loading`/`loaded` booleans, which
    /// conflated "in flight" with "failed").
    pub status: RadioFavoritesStatus,
    /// Union of favorite station coordinates (`31237:pubkey:d`) across all
    /// active non-deleted favorites lists.
    pub favorites: HashSet<String>,
    /// Coordinate of the user's primary/active list event (`30078:pubkey:d`),
    /// used as the mutation target when toggling hearts.
    pub list_coordinate: Option<String>,
    /// All active non-deleted favorites lists for the user (supports users with
    /// multiple named lists created in WaveFunc).
    pub lists: Vec<RadioFavoritesList>,
}

/// Global favorites state
pub static RADIO_FAVORITES: GlobalSignal<RadioFavoritesState> = Signal::global(Default::default);

/// Serializes loads: at most one fetch runs; concurrent callers wait on the
/// lock and observe the winner's result ("join an in-flight load" — the old
/// boolean guard turned this case into a spurious failure).
static LOAD_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

fn load_lock() -> &'static tokio::sync::Mutex<()> {
    LOAD_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Serializes toggles so the read-modify-write cycle (read set → sign →
/// publish → write set) can't interleave: two rapid toggles would otherwise
/// both compute from the same base set and the later publish would silently
/// drop the first station.
static TOGGLE_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

fn toggle_lock() -> &'static tokio::sync::Mutex<()> {
    TOGGLE_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Whether a station coordinate is favorited.
pub fn is_favorite(coordinate: &str) -> bool {
    RADIO_FAVORITES.read().favorites.contains(coordinate)
}

/// Current favorites coordinate set, read non-subscribing (for callers like
/// the /radio effect that must not re-run when the set changes — they peek
/// to decide cache staleness instead of subscribing).
pub fn favorites_snapshot() -> HashSet<String> {
    RADIO_FAVORITES.peek().favorites.clone()
}

/// Cancel-safe `Loading` marker: when the load future is dropped before
/// writing a terminal state (`Loaded`/`Failed`), demote the status back to
/// `Idle`. Dioxus cancels component-owned futures on unmount ("ensure that
/// the state is restored when the future is dropped" — Cancel Safety, Dioxus
/// async docs); without this guard a mid-load unmount stranded
/// `loading = true` forever, after which every favorites attempt surfaced
/// "Couldn't load your favorites from relays" until logout.
struct LoadingGuard;

impl LoadingGuard {
    fn arm() -> Self {
        RADIO_FAVORITES.write().status = RadioFavoritesStatus::Loading;
        Self
    }
}

impl Drop for LoadingGuard {
    fn drop(&mut self) {
        // `try_write_unchecked` (never panics on a dropped global): during
        // runtime teardown this task may be dropped along with the Runtime,
        // in which case the global's storage is already gone and there is
        // nothing to restore.
        if let Ok(mut state) = RADIO_FAVORITES.try_write_unchecked()
            && state.status == RadioFavoritesStatus::Loading {
                state.status = RadioFavoritesStatus::Idle;
            }
    }
}

/// Load the user's favorites list from relays.
///
/// - No-op (`Ok`) when already `Loaded`.
/// - Concurrent callers coalesce on `LOAD_LOCK` and observe the in-flight
///   attempt's result.
/// - Cancel-safe: a caller dropped mid-attempt demotes `Loading` → `Idle`
///   (retryable) instead of stranding the latch.
/// - Client-rebuild aware: retries once on the current client when the
///   captured one was swapped out by a login/logout rebuild mid-flight.
///
/// Returns `Err` only when a fetch genuinely failed (status left `Failed`;
/// the next call retries). Not-yet-signed-in callers also return `Err`
/// while leaving the status at `Idle` — the UI distinguishes that case via
/// `HAS_SIGNER` before calling.
pub async fn load() -> Result<(), String> {
    if RADIO_FAVORITES.read().status.is_loaded() {
        return Ok(());
    }
    let _guard = load_lock().lock().await;
    // Re-check after acquiring: the previous holder may have completed.
    if RADIO_FAVORITES.read().status.is_loaded() {
        return Ok(());
    }
    let is_read_only = matches!(
        crate::stores::auth_store::AUTH_STATE.read().login_method,
        Some(crate::stores::auth_store::LoginMethod::ReadOnly)
    );
    let pubkey = if *nostr_client::HAS_SIGNER.read() {
        let Ok(pk) = nostr_client::get_cached_pubkey() else {
            return Err("No cached pubkey".to_string());
        };
        pk
    } else if is_read_only {
        let Some(pk_str) = crate::stores::auth_store::get_pubkey() else {
            return Err("Not signed in".to_string());
        };
        PublicKey::from_bech32(&pk_str)
            .or_else(|_| PublicKey::from_hex(&pk_str))
            .map_err(|e| format!("Invalid pubkey: {e}"))?
    } else {
        return Err("Not signed in".to_string());
    };

    crate::stores::relay::wait_for_user_relays(Duration::from_secs(10), "radio favorites").await;

    let filter = Filter::new()
        .kind(Kind::from(30078))
        .author(pubkey)
        .custom_tag(
            SingleLetterTag::from_char('l').unwrap(),
            FAVORITES_LIST_LABEL,
        )
        .limit(30);

    let _loading = LoadingGuard::arm();

    let events = match nostr_client::fetch_radio_events(filter, Duration::from_secs(10)).await {
        Ok(events) => events,
        Err(err) => {
            // A failed fetch is NOT "no list exists" — leaving the status at
            // `Failed` (not `Loaded`) means the next toggle/visit retries instead
            // of publishing a fresh list (new random d-tag) that orphans the
            // user's previously published favorites.
            log::warn!("Failed to load radio favorites (will retry on next attempt): {err}");
            RADIO_FAVORITES.write().status = RadioFavoritesStatus::Failed(err.clone());
            return Err(err);
        }
    };

    // Fetch NIP-09 deletions targeting the discovered list coordinates so
    // deleted lists are excluded. Include `#a` on the filter to satisfy
    // `relay.wavefunc.live`'s strict social-target filter policy.
    let list_coords: Vec<String> = events
        .iter()
        .filter_map(|e| {
            let d = e.tags.identifier()?;
            Some(format!("30078:{}:{}", e.pubkey.to_hex(), d))
        })
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let deletion_events = if list_coords.is_empty() {
        Vec::new()
    } else {
        let del_filter = Filter::new()
            .kind(Kind::EventDeletion)
            .author(pubkey)
            .custom_tags(SingleLetterTag::from_char('a').unwrap(), list_coords)
            .limit(100);
        nostr_client::fetch_radio_events(del_filter, Duration::from_secs(5))
            .await
            .unwrap_or_default()
    };

    let active_lists = resolve_active_lists(&events, &deletion_events);
    let mut state = RADIO_FAVORITES.write();
    state.status = RadioFavoritesStatus::Loaded;
    apply_active_lists(&mut state, active_lists);
    Ok(())
}

/// Extract list display name from `name` tag or JSON `content.name`.
fn extract_list_name(event: &nostr::event::Event) -> String {
    if let Some(name) = event
        .tags
        .iter()
        .find(|t| t.kind() == "name")
        .and_then(|t| t.content())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return name.to_string();
    }
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&event.content)
        && let Some(name) = val
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return name.to_string();
    }
    DEFAULT_LIST_NAME.to_string()
}

/// Deduplicate kind-30078 favorites lists by `d` tag (newest wins) while
/// filtering out any event or address deleted by a NIP-09 `kind 5` event
/// signed by the same author. Pure; testable without a Dioxus runtime.
pub(crate) fn resolve_active_lists(
    list_events: &[nostr::event::Event],
    deletion_events: &[nostr::event::Event],
) -> Vec<RadioFavoritesList> {
    let mut deleted_ids: HashSet<String> = HashSet::new();
    let mut deleted_coords: HashMap<String, u64> = HashMap::new();
    for del in deletion_events {
        let del_ts = del.created_at.as_secs();
        for tag in del.tags.iter() {
            let slice = tag.as_slice();
            match (slice.first().map(String::as_str), slice.get(1)) {
                (Some("e"), Some(eid)) => {
                    deleted_ids.insert(eid.clone());
                }
                (Some("a"), Some(coord)) => {
                    deleted_coords
                        .entry(coord.clone())
                        .and_modify(|ts| *ts = (*ts).max(del_ts))
                        .or_insert(del_ts);
                }
                _ => {}
            }
        }
    }

    let mut newest_by_coord: HashMap<String, &nostr::event::Event> = HashMap::new();
    for ev in list_events {
        if deleted_ids.contains(&ev.id.to_hex()) {
            continue;
        }
        let Some(d) = ev.tags.identifier().filter(|d| !d.is_empty()) else {
            continue;
        };
        let coord = format!("30078:{}:{}", ev.pubkey.to_hex(), d);
        if deleted_coords
            .get(&coord)
            .is_some_and(|del_ts| *del_ts >= ev.created_at.as_secs())
        {
            continue;
        }
        newest_by_coord
            .entry(coord)
            .and_modify(|existing| {
                if ev.created_at > existing.created_at {
                    *existing = ev;
                }
            })
            .or_insert(ev);
    }

    let mut lists: Vec<RadioFavoritesList> = newest_by_coord
        .into_iter()
        .map(|(coordinate, ev)| RadioFavoritesList {
            coordinate,
            d_tag: ev.tags.identifier().unwrap_or_default().to_string(),
            name: extract_list_name(ev),
            created_at: ev.created_at.as_secs(),
            stations: favorites_from_tags(ev.tags.iter()),
        })
        .collect();
    lists.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.d_tag.cmp(&b.d_tag))
    });
    lists
}

/// Apply resolved active lists to `RadioFavoritesState` (pure; testable).
fn apply_active_lists(state: &mut RadioFavoritesState, lists: Vec<RadioFavoritesList>) {
    let mut union = HashSet::new();
    for list in &lists {
        union.extend(list.stations.iter().cloned());
    }
    // Prefer a list named "My Favorite Stations" as the default mutation target,
    // otherwise fall back to the most recently updated list.
    let primary_coord = lists
        .iter()
        .find(|l| l.name.eq_ignore_ascii_case(DEFAULT_LIST_NAME))
        .or_else(|| lists.first())
        .map(|l| l.coordinate.clone());
    state.list_coordinate = primary_coord;
    state.favorites = union;
    state.lists = lists;
}

/// Populate state from a single kind 30078 list event (pure; testable without
/// a Dioxus runtime).
#[cfg(test)]
fn apply_list_event(state: &mut RadioFavoritesState, event: &nostr::event::Event) {
    let lists = resolve_active_lists(std::slice::from_ref(event), &[]);
    apply_active_lists(state, lists);
}

/// The stations a list's tags favorite: the `a` entries that name a station.
/// Only `tag[1]` is read, as the list is written (and as WaveFunc reads it).
fn favorites_from_tags<'a>(tags: impl IntoIterator<Item = &'a Tag>) -> HashSet<String> {
    tags.into_iter()
        .filter(|tag| tag.kind() == "a")
        .filter_map(|tag| tag.content())
        .filter(|coordinate| coordinate.starts_with("31237:"))
        .map(str::to_string)
        .collect()
}

/// The change to an existing list that favorites `coordinate`.
fn add_favorite(coordinate: &str) -> ListMutation {
    ListMutation::add(Tag::custom("a", [coordinate.to_string()]))
}

/// The change that unfavorites it: every `a` entry naming it, and nothing
/// else.
fn remove_favorite(coordinate: &str) -> ListMutation {
    let coordinate = coordinate.to_string();
    ListMutation::remove_where(move |tag| {
        tag.kind() == "a" && tag.content() == Some(coordinate.as_str())
    })
}

/// Build the list event tags: `d`, `l` label, `name`, NIP-31 `alt`, then
/// plain 2-element `a` entries sorted for determinism (WaveFunc reads only
/// `tag[1]`). Pure; testable without a Dioxus runtime.
fn build_list_tags(d_tag: &str, name: &str, favorites: &HashSet<String>) -> Vec<Tag> {
    let mut tags = vec![
        Tag::custom("d", vec![d_tag]),
        Tag::custom("l", vec![FAVORITES_LIST_LABEL]),
        Tag::custom("name", vec![name]),
        Tag::custom("alt", vec!["Radio station favorites list"]),
    ];
    let mut coords: Vec<&String> = favorites.iter().collect();
    coords.sort();
    for coord in coords {
        tags.push(Tag::custom("a", vec![coord.clone()]));
    }
    tags
}

/// Toggle a station in the user's favorites list.
///
/// Ensures the existing list is loaded first — the first toggle of a session
/// must not create a second list beside one the user already has — creates
/// the default list on the first favorite, and returns the station's new
/// favorite state (`true` = now favorited). Toggles are serialized through
/// an async mutex, and each is delivered before the signal moves, so two
/// rapid toggles cannot both compute from the same list.
pub async fn toggle_favorite(
    station: &crate::utils::radio::RadioStation,
) -> std::result::Result<bool, String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("Sign in to favorite stations".to_string());
    }
    let _guard = toggle_lock().lock().await;
    if !RADIO_FAVORITES.read().status.is_loaded() {
        let _ = load().await;
    }
    if !RADIO_FAVORITES.read().status.is_loaded() {
        return Err("Couldn't load your favorites from relays — try again".to_string());
    }
    let pubkey = nostr_client::get_cached_pubkey()?;
    let coordinate = station.coordinate.clone();
    let (target_d_tags, has_list, currently_favorite) = {
        let state = RADIO_FAVORITES.read();
        let currently_fav = state.favorites.contains(&coordinate);
        // When removing a favorite that appears in multiple lists, remove it
        // from EVERY list containing it so the station is truly unfavorited.
        let coords: Vec<String> = if currently_fav {
            let matching: Vec<String> = state
                .lists
                .iter()
                .filter(|l| l.stations.contains(&coordinate))
                .map(|l| l.coordinate.clone())
                .collect();
            if matching.is_empty() {
                state.list_coordinate.clone().into_iter().collect()
            } else {
                matching
            }
        } else {
            state.list_coordinate.clone().into_iter().collect()
        };
        let d_tags: Vec<String> = coords
            .iter()
            .filter_map(|c| c.split(':').nth(2).map(|s| s.to_string()))
            .filter(|d| !d.is_empty())
            .collect();
        (d_tags, !coords.is_empty(), currently_fav)
    };
    let now_favorite = !currently_favorite;

    // Ensure the GOSSIP-only radio relay is connected so both base verification
    // and publish delivery reach `wss://relay.wavefunc.live` alongside the
    // user's write relays.
    let radio_relay_url = if let Some(client) = nostr_client::get_client() {
        crate::stores::relay::ensure_radio_relay_connected(&client).await
    } else {
        None
    };
    let publish_targets = crate::stores::relay::radio_publish_target_relays();

    let updated_entries: Vec<(String, HashSet<String>)> = if !has_list {
        // No list yet, as the completed load established: create the default
        // one with a random UUID d-tag.
        let d_tag = uuid::Uuid::new_v4().to_string();
        let mut favorites = HashSet::new();
        favorites.insert(coordinate.clone());
        let content = serde_json::json!({ "name": DEFAULT_LIST_NAME }).to_string();
        let builder = EventBuilder::new(Kind::from(30078), content)
            .tags(build_list_tags(&d_tag, DEFAULT_LIST_NAME, &favorites));
        let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
            .await
            .map_err(|e| format!("Failed to sign: {e}"))?;
        let event_id = event.id;
        let mut metadata = HashMap::new();
        metadata.insert(
            crate::stores::publish_queue::processor::ALLOW_WRITE_FALLBACK.to_string(),
            "1".to_string(),
        );
        crate::stores::publish_queue::enqueue_and_await(
            event,
            crate::stores::publish_queue::types::QueueEventType::Other("radio".to_string()),
            Some(publish_targets),
            metadata,
        )
        .await?;
        log::info!("Favorites list {d_tag} is event {event_id}");
        vec![(d_tag, favorites)]
    } else {
        let d_tags_to_update = if target_d_tags.is_empty() {
            vec![uuid::Uuid::new_v4().to_string()]
        } else {
            target_d_tags
        };
        let mut results = Vec::with_capacity(d_tags_to_update.len());
        for d_tag in d_tags_to_update {
            // An edit is a delta on each list's newest verified version. Pass `#l`
            // and the radio relay so `wss://relay.wavefunc.live` accepts the base
            // probe and receives the updated list alongside the user's write relays.
            let mutation = if now_favorite {
                add_favorite(&coordinate)
            } else {
                remove_favorite(&coordinate)
            };
            let extra_probe_relays: Vec<String> = radio_relay_url.clone().into_iter().collect();
            let options = ReplaceablePublishOptions {
                extra_filter_tags: vec![(
                    SingleLetterTag::from_char('l').unwrap(),
                    FAVORITES_LIST_LABEL.to_string(),
                )],
                extra_probe_relays,
                target_relays: Some(publish_targets.clone()),
                allow_write_fallback: true,
            };
            let published = publish_verified_replaceable_with_options(
                Kind::from(30078),
                Some(d_tag.clone()),
                mutation,
                crate::stores::publish_queue::types::QueueEventType::Other("radio".to_string()),
                options,
            )
            .await
            .map_err(|e| e.to_string())?;
            wait_for_delivery(published.event_id, "radio favorites").await?;
            log::info!("Favorites list {d_tag} is event {}", published.event_id);
            results.push((d_tag, favorites_from_tags(published.tags.iter())));
        }
        results
    };

    let now_secs = crate::platform::timestamp::now_secs();
    let mut state = RADIO_FAVORITES.write();
    let mut last_coord = None;
    for (d_tag, updated_list_favorites) in updated_entries {
        let coord_str = format!("30078:{pubkey}:{d_tag}");
        if let Some(existing_list) = state.lists.iter_mut().find(|l| l.coordinate == coord_str) {
            existing_list.stations = updated_list_favorites;
            existing_list.created_at = now_secs;
        } else {
            state.lists.push(RadioFavoritesList {
                coordinate: coord_str.clone(),
                d_tag,
                name: DEFAULT_LIST_NAME.to_string(),
                created_at: now_secs,
                stations: updated_list_favorites,
            });
        }
        last_coord = Some(coord_str);
    }
    let mut union = HashSet::new();
    for list in &state.lists {
        union.extend(list.stations.iter().cloned());
    }
    state.favorites = union;
    if state.list_coordinate.is_none() {
        state.list_coordinate = last_coord;
    }
    state.status = RadioFavoritesStatus::Loaded;
    Ok(now_favorite)
}

/// Select which of the user's Kind 30078 radio favorites lists receives new hearts.
#[allow(dead_code)]
pub fn set_active_list(coordinate: &str) {
    let mut state = RADIO_FAVORITES.write();
    if state.lists.iter().any(|l| l.coordinate == coordinate) {
        state.list_coordinate = Some(coordinate.to_string());
    }
}

/// Create a new named Kind 30078 radio favorites list and make it active.
#[allow(dead_code)]
pub async fn create_list(name: &str) -> Result<RadioFavoritesList, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("List name cannot be empty".to_string());
    }
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("Sign in to create a favorites list".to_string());
    }
    let _guard = toggle_lock().lock().await;
    let pubkey = nostr_client::get_cached_pubkey()?;
    if let Some(client) = nostr_client::get_client() {
        let _ = crate::stores::relay::ensure_radio_relay_connected(&client).await;
    }
    let publish_targets = crate::stores::relay::radio_publish_target_relays();
    let d_tag = uuid::Uuid::new_v4().to_string();
    let empty: HashSet<String> = HashSet::new();
    let content = serde_json::json!({ "name": trimmed }).to_string();
    let builder = EventBuilder::new(Kind::from(30078), content)
        .tags(build_list_tags(&d_tag, trimmed, &empty));
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign: {e}"))?;
    let mut metadata = HashMap::new();
    metadata.insert(
        crate::stores::publish_queue::processor::ALLOW_WRITE_FALLBACK.to_string(),
        "1".to_string(),
    );
    crate::stores::publish_queue::enqueue_and_await(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("radio".to_string()),
        Some(publish_targets),
        metadata,
    )
    .await?;
    let coord = format!("30078:{pubkey}:{d_tag}");
    let created = RadioFavoritesList {
        coordinate: coord.clone(),
        d_tag,
        name: trimmed.to_string(),
        created_at: crate::platform::timestamp::now_secs(),
        stations: empty,
    };
    let mut state = RADIO_FAVORITES.write();
    state.lists.insert(0, created.clone());
    state.list_coordinate = Some(coord);
    state.status = RadioFavoritesStatus::Loaded;
    Ok(created)
}

/// Reset state (logout). Also drops the session radio list cache so a
/// different account never sees the previous user's pages.
pub fn reset() {
    *RADIO_FAVORITES.write() = RadioFavoritesState::default();
    crate::stores::audio::radio_cache::clear_all();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::replaceable_publish::preview_mutation;

    fn list_event(d: &str, coords: &[&str], created_at: u64) -> nostr::event::Event {
        let mut tags = vec![
            Tag::custom("d", vec![d]),
            Tag::custom("l", vec![FAVORITES_LIST_LABEL]),
            Tag::custom("name", vec![DEFAULT_LIST_NAME]),
        ];
        for c in coords {
            tags.push(Tag::custom("a", vec![c.to_string()]));
        }
        // Non-station `a` entry must be ignored by the parser
        tags.push(Tag::custom("a",
            vec!["30078:aaaa:other-kind-list".to_string()],
        ));
        let keys = nostr::key::Keys::generate();
        EventBuilder::new(Kind::from(30078), r#"{"name":"My Favorite Stations"}"#)
            .custom_created_at(Timestamp::from(created_at))
            .tags(tags)
            .finalize(&keys)
            .unwrap()
    }

    #[test]
    fn test_apply_list_event_filters_to_station_coords() {
        let mut state = RadioFavoritesState::default();
        let event = list_event("uuid-1", &["31237:aa:st-1", "31237:bb:st-2"], 100);
        apply_list_event(&mut state, &event);
        assert_eq!(state.favorites.len(), 2);
        assert!(state.favorites.contains("31237:aa:st-1"));
        assert!(state.favorites.contains("31237:bb:st-2"));
        assert_eq!(
            state.list_coordinate.as_deref(),
            Some(format!("30078:{}:uuid-1", event.pubkey.to_hex()).as_str())
        );
    }

    #[test]
    fn test_build_list_tags_shape() {
        let mut favorites = HashSet::new();
        favorites.insert("31237:aa:z".to_string());
        favorites.insert("31237:aa:a".to_string());
        let tags = build_list_tags("d-1", DEFAULT_LIST_NAME, &favorites);
        let slices: Vec<Vec<String>> = tags
            .iter()
            .map(|t| t.as_slice().iter().map(|s| s.to_string()).collect())
            .collect();
        // d, l, name, alt, then sorted plain a-tags
        assert_eq!(slices[0], vec!["d".to_string(), "d-1".to_string()]);
        assert_eq!(
            slices[1],
            vec!["l".to_string(), FAVORITES_LIST_LABEL.to_string()]
        );
        assert_eq!(
            slices[2],
            vec!["name".to_string(), DEFAULT_LIST_NAME.to_string()]
        );
        assert_eq!(slices[3][0], "alt");
        assert_eq!(slices[4], vec!["a".to_string(), "31237:aa:a".to_string()]);
        assert_eq!(slices[5], vec!["a".to_string(), "31237:aa:z".to_string()]);
    }

    /// An edit is one entry's worth: the other favorites, the list's own
    /// tags and anything another client put there stay, and the first
    /// favorite of a list carries the `d` tag the publisher gives it.
    #[test]
    fn a_toggle_is_one_entry_of_a_delta() {
        let base = list_event("uuid-1", &["31237:aa:st-1", "31237:bb:st-2"], 100);
        let added = preview_mutation(
            Some(&base),
            &add_favorite("31237:cc:st-3"),
            Some("uuid-1"),
        );
        assert_eq!(
            favorites_from_tags(added.iter()),
            HashSet::from([
                "31237:aa:st-1".to_string(),
                "31237:bb:st-2".to_string(),
                "31237:cc:st-3".to_string(),
            ])
        );
        // d, l, name and the fixture's non-station `a` entry are still there.
        assert_eq!(added.iter().filter(|tag| tag.kind() != "a").count(), 3);
        assert_eq!(added.iter().filter(|tag| tag.kind() == "a").count(), 4);

        let removed = preview_mutation(
            Some(&base),
            &remove_favorite("31237:aa:st-1"),
            Some("uuid-1"),
        );
        assert_eq!(
            favorites_from_tags(removed.iter()),
            HashSet::from(["31237:bb:st-2".to_string()])
        );
        // Adding a favorite that is already there changes nothing.
        assert_eq!(
            preview_mutation(Some(&base), &add_favorite("31237:aa:st-1"), Some("uuid-1")),
            base.tags.to_vec()
        );

        let first = preview_mutation(None, &add_favorite("31237:aa:st-1"), Some("new-list"));
        assert_eq!(
            first.iter().map(|t| t.as_slice().to_vec()).collect::<Vec<_>>(),
            vec![vec!["d", "new-list"], vec!["a", "31237:aa:st-1"]]
        );
    }

    #[test]
    fn test_status_is_loaded_only_for_loaded() {
        assert!(!RadioFavoritesStatus::Idle.is_loaded());
        assert!(!RadioFavoritesStatus::Loading.is_loaded());
        assert!(RadioFavoritesStatus::Loaded.is_loaded());
        assert!(!RadioFavoritesStatus::Failed("err".into()).is_loaded());
    }

    #[test]
    fn test_resolve_active_lists_filters_nip09_deleted_and_merges_multi_list() {
        let keys = nostr::key::Keys::generate();
        let make_list = |d: &str, name: &str, coords: &[&str], ts: u64| {
            let mut tags = vec![
                Tag::custom("d", vec![d]),
                Tag::custom("l", vec![FAVORITES_LIST_LABEL]),
                Tag::custom("name", vec![name]),
            ];
            for c in coords {
                tags.push(Tag::custom("a", vec![c.to_string()]));
            }
            EventBuilder::new(
                Kind::from(30078),
                serde_json::json!({ "name": name }).to_string(),
            )
            .custom_created_at(Timestamp::from(ts))
            .tags(tags)
            .finalize(&keys)
            .unwrap()
        };

        let list_default = make_list("def-1", DEFAULT_LIST_NAME, &["31237:aa:st-1"], 100);
        let list_extra = make_list("extra-2", "Late Night", &["31237:bb:st-2"], 200);
        let list_deleted = make_list("del-3", "Old List", &["31237:cc:st-3"], 150);

        let del_coord = format!("30078:{}:del-3", keys.public_key().to_hex());
        let del_event = EventBuilder::new(Kind::EventDeletion, "")
            .custom_created_at(Timestamp::from(160))
            .tags([Tag::custom("a", vec![del_coord])])
            .finalize(&keys)
            .unwrap();

        let active = resolve_active_lists(&[list_default, list_extra, list_deleted], &[del_event]);
        assert_eq!(active.len(), 2);
        let mut state = RadioFavoritesState::default();
        apply_active_lists(&mut state, active);
        assert_eq!(
            state.favorites,
            HashSet::from([
                "31237:aa:st-1".to_string(),
                "31237:bb:st-2".to_string(),
            ])
        );
        // Prefers the default list as primary mutation target.
        assert!(state
            .list_coordinate
            .as_deref()
            .is_some_and(|c| c.ends_with(":def-1")));
    }
}
