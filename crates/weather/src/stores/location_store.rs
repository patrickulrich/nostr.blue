use std::sync::atomic::{AtomicU64, Ordering};

use dioxus::prelude::*;

use nostrblue_platform::storage;
use nostrblue_services_api::weather::LocationCandidate;

const LOCATIONS_KEY: &str = "nostr_blue_weather_locations";
const SELECTED_KEY: &str = "nostr_blue_weather_selected";

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct SavedLocation {
    pub id: String,
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    pub timezone: Option<String>,
    pub country: Option<String>,
    pub admin1: Option<String>,
    pub is_current_gps: bool,
}

pub static LOCATIONS: GlobalSignal<Vec<SavedLocation>> = Signal::global(Vec::new);
pub static SELECTED_LOCATION_INDEX: GlobalSignal<usize> = Signal::global(|| 0);

/// Runtime-free monotonic generation counter guarding `init_gps_location` across
/// `.await` points so a logout, account switch, or newer GPS lookup prevents a
/// stale GPS callback from mutating `LOCATIONS`, `SELECTED_LOCATION_INDEX`, or storage.
static GPS_INIT_GEN: AtomicU64 = AtomicU64::new(0);

/// Invalidate any in-flight GPS geolocation / reverse-geocoding task.
/// Safe to invoke outside a Dioxus runtime.
pub fn invalidate_gps_init() {
    GPS_INIT_GEN.fetch_add(1, Ordering::SeqCst);
}

#[cfg(test)]
pub(crate) fn current_gps_init_gen() -> u64 {
    GPS_INIT_GEN.load(Ordering::SeqCst)
}

pub(crate) fn is_gps_init_current(captured_gen: u64) -> bool {
    GPS_INIT_GEN.load(Ordering::SeqCst) == captured_gen
}

pub fn init_from_cache() {
    if let Ok(locs) = storage::get::<Vec<SavedLocation>>(LOCATIONS_KEY)
        && !locs.is_empty()
    {
        *LOCATIONS.write() = locs;
    }
    if let Ok(idx) = storage::get::<usize>(SELECTED_KEY)
        && idx < LOCATIONS.peek().len()
    {
        *SELECTED_LOCATION_INDEX.write() = idx;
    }
}

fn save_to_cache() {
    let _ = storage::set(LOCATIONS_KEY, &*LOCATIONS.peek());
    let _ = storage::set(SELECTED_KEY, &*SELECTED_LOCATION_INDEX.peek());
}

/// Add a location (or return the index of an existing matching one) and
/// optionally select it immediately.
pub fn add_location_and_select(loc: SavedLocation, select: bool) -> usize {
    let is_gps = loc.is_current_gps;
    let prev_selected_id = get_selected_id();
    let existing_pos = LOCATIONS.peek().iter().position(|l| {
        (l.is_current_gps && is_gps)
            || ((l.lat - loc.lat).abs() < 0.01 && (l.lon - loc.lon).abs() < 0.01)
    });
    let idx = if let Some(pos) = existing_pos {
        pos
    } else if is_gps {
        LOCATIONS.write().insert(0, loc);
        0
    } else {
        let mut locs = LOCATIONS.write();
        locs.push(loc);
        locs.len() - 1
    };
    if select {
        let prev_idx = *SELECTED_LOCATION_INDEX.peek();
        *SELECTED_LOCATION_INDEX.write() = idx;
        let next_selected_id = get_selected_id();
        if prev_idx != idx || prev_selected_id != next_selected_id {
            super::weather_store::invalidate_in_flight_fetches();
            *super::weather_store::WEATHER_ERROR.write() = None;
        }
    }
    save_to_cache();
    if !is_gps {
        super::notify_prefs_changed();
    }
    idx
}

pub fn add_location(loc: SavedLocation) {
    let _ = add_location_and_select(loc, false);
}

/// Add a location from search results and immediately select it so the weather
/// dashboard switches straight to the newly chosen city.
pub fn add_location_from_candidate(candidate: &LocationCandidate) -> SavedLocation {
    let loc = SavedLocation {
        id: format!("{}_{}", candidate.id, candidate.latitude),
        name: format_location_name(
            &candidate.name,
            candidate.admin1.as_deref(),
            candidate.country.as_deref(),
        ),
        lat: candidate.latitude,
        lon: candidate.longitude,
        timezone: candidate.timezone.clone(),
        country: candidate.country.clone(),
        admin1: candidate.admin1.clone(),
        is_current_gps: false,
    };
    add_location_and_select(loc.clone(), true);
    loc
}

pub fn remove_location(id: &str) {
    let mut locs = LOCATIONS.write();
    if let Some(pos) = locs.iter().position(|l| l.id == id) {
        let was_gps = locs[pos].is_current_gps;
        let removed_id = locs[pos].id.clone();
        locs.remove(pos);
        let mut idx = SELECTED_LOCATION_INDEX.write();
        if locs.is_empty() {
            *idx = 0;
        } else if *idx >= locs.len() {
            *idx = locs.len() - 1;
        } else if pos < *idx {
            *idx = idx.saturating_sub(1);
        }
        drop(idx);
        drop(locs);
        super::weather_store::invalidate_in_flight_fetches();
        super::weather_store::evict_weather_cache_for_location(&removed_id);
        *super::weather_store::WEATHER_ERROR.write() = None;
        save_to_cache();
        if !was_gps {
            super::notify_prefs_changed();
        }
    }
}

/// Reorder a saved location from index `from` to index `to`, keeping the
/// currently selected location focused and syncing changes via NIP-78.
pub fn reorder_location(from: usize, to: usize) {
    let mut locs = LOCATIONS.write();
    if from >= locs.len() || to >= locs.len() || from == to {
        return;
    }
    let selected_id = locs
        .get(*SELECTED_LOCATION_INDEX.peek())
        .map(|l| l.id.clone());
    let item = locs.remove(from);
    locs.insert(to, item);
    if let Some(sel_id) = selected_id
        && let Some(new_idx) = locs.iter().position(|l| l.id == sel_id)
    {
        *SELECTED_LOCATION_INDEX.write() = new_idx;
    }
    drop(locs);
    save_to_cache();
    super::notify_prefs_changed();
}

pub fn select_location(index: usize) {
    let len = LOCATIONS.peek().len();
    if len == 0 || index >= len {
        return;
    }
    let prev_idx = *SELECTED_LOCATION_INDEX.peek();
    let is_gps = LOCATIONS
        .peek()
        .get(index)
        .map(|l| l.is_current_gps)
        .unwrap_or(true);
    *SELECTED_LOCATION_INDEX.write() = index;
    if prev_idx != index {
        super::weather_store::invalidate_in_flight_fetches();
        *super::weather_store::WEATHER_ERROR.write() = None;
    }
    save_to_cache();
    if !is_gps {
        super::notify_prefs_changed();
    }
}

/// Cycle to the next (`delta = 1`) or previous (`delta = -1`) saved location.
pub fn step_location(delta: isize) {
    let len = LOCATIONS.peek().len();
    if len <= 1 {
        return;
    }
    let cur = *SELECTED_LOCATION_INDEX.peek() as isize;
    let next = (cur + delta).rem_euclid(len as isize) as usize;
    select_location(next);
}

pub fn get_selected() -> Option<SavedLocation> {
    let locs = LOCATIONS.read();
    let idx = *SELECTED_LOCATION_INDEX.read();
    locs.get(idx).cloned()
}

/// Non-reactive lookup of the currently selected location (safe in async store code).
pub fn get_selected_peek() -> Option<SavedLocation> {
    let locs = LOCATIONS.peek();
    let idx = *SELECTED_LOCATION_INDEX.peek();
    locs.get(idx).cloned()
}

/// Non-reactive lookup of the currently selected location ID (safe in async fetch guards).
pub fn get_selected_id() -> Option<String> {
    let locs = LOCATIONS.peek();
    let idx = *SELECTED_LOCATION_INDEX.peek();
    locs.get(idx).map(|l| l.id.clone())
}

/// Non-reactive check whether `id` is still present in saved locations.
pub fn has_location(id: &str) -> bool {
    LOCATIONS.peek().iter().any(|l| l.id == id)
}

/// Fetch current GPS position, reverse-geocode its city name, update (or insert
/// at index 0) the GPS location slot, and select it immediately.
///
/// Guarded by runtime-free `GPS_INIT_GEN` across both `.await` boundaries so a
/// logout, account switch, or newer GPS lookup cancels stale state writes.
pub async fn init_gps_location() -> Result<SavedLocation, String> {
    let gps_gen = GPS_INIT_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let (lat, lon) = nostrblue_platform::geolocation::get_current_position().await?;
    if !is_gps_init_current(gps_gen) {
        return Err("GPS location request cancelled by account or session change".to_string());
    }

    let (resolved_name, resolved_admin, resolved_country) =
        match nostrblue_services_api::geocoding::reverse_geocode_city(lat, lon).await {
            Ok(Some(geo)) if !geo.display_name.trim().is_empty() => (
                geo.display_name,
                geo.state,
                geo.country,
            ),
            _ => ("Current Location".to_string(), None, None),
        };

    if !is_gps_init_current(gps_gen) {
        return Err("GPS location request cancelled by account or session change".to_string());
    }

    let updated = SavedLocation {
        id: "gps".to_string(),
        name: resolved_name,
        lat,
        lon,
        timezone: None,
        country: resolved_country,
        admin1: resolved_admin,
        is_current_gps: true,
    };

    if dioxus::core::Runtime::try_current().is_none() {
        return Err("Weather runtime unavailable".to_string());
    }

    let mut locs = LOCATIONS.write();
    if let Some(pos) = locs.iter().position(|l| l.is_current_gps) {
        let existing_id = locs[pos].id.clone();
        locs[pos] = SavedLocation {
            id: existing_id,
            ..updated.clone()
        };
        let ret = locs[pos].clone();
        drop(locs);
        *SELECTED_LOCATION_INDEX.write() = pos;
        super::weather_store::invalidate_in_flight_fetches();
        *super::weather_store::WEATHER_ERROR.write() = None;
        save_to_cache();
        return Ok(ret);
    }
    locs.insert(0, updated.clone());
    drop(locs);
    *SELECTED_LOCATION_INDEX.write() = 0;
    super::weather_store::invalidate_in_flight_fetches();
    *super::weather_store::WEATHER_ERROR.write() = None;
    save_to_cache();
    Ok(updated)
}

/// Pure merge of remote synced non-GPS cities with any existing device-local
/// GPS entry. Preserves local GPS at index 0, strips any unexpected remote GPS
/// entries, and resolves the target selected index.
pub(crate) fn merge_synced_locations(
    current: &[SavedLocation],
    current_selected: usize,
    remote: Vec<SavedLocation>,
    selected_id: Option<String>,
) -> (Vec<SavedLocation>, usize) {
    let mut merged: Vec<SavedLocation> = Vec::new();
    if let Some(local_gps) = current.iter().find(|l| l.is_current_gps) {
        merged.push(local_gps.clone());
    }
    for loc in remote {
        if loc.is_current_gps {
            continue;
        }
        let dup = merged.iter().any(|existing| {
            existing.id == loc.id
                || ((existing.lat - loc.lat).abs() < 0.01 && (existing.lon - loc.lon).abs() < 0.01)
        });
        if !dup {
            merged.push(loc);
        }
    }
    let next_idx = if let Some(ref target_id) = selected_id {
        merged.iter().position(|l| &l.id == target_id).unwrap_or(0)
    } else if current
        .get(current_selected)
        .is_some_and(|l| l.is_current_gps)
        && merged.first().is_some_and(|l| l.is_current_gps)
    {
        0
    } else {
        current_selected.min(merged.len().saturating_sub(1))
    };
    (merged, next_idx)
}

pub(crate) fn apply_synced_locations(remote: Vec<SavedLocation>, selected_id: Option<String>) {
    let current = LOCATIONS.peek().clone();
    let current_idx = *SELECTED_LOCATION_INDEX.peek();
    let prev_selected_id = current.get(current_idx).map(|l| l.id.clone());
    let (merged, next_idx) = merge_synced_locations(&current, current_idx, remote, selected_id);
    let next_selected_id = merged.get(next_idx).map(|l| l.id.clone());
    let removed_ids: Vec<String> = current
        .iter()
        .filter(|old| !merged.iter().any(|m| m.id == old.id))
        .map(|old| old.id.clone())
        .collect();
    if merged != current {
        *LOCATIONS.write() = merged;
    }
    if next_idx != current_idx || next_selected_id != prev_selected_id {
        *SELECTED_LOCATION_INDEX.write() = next_idx;
        super::weather_store::invalidate_in_flight_fetches();
        *super::weather_store::WEATHER_ERROR.write() = None;
    }
    for removed_id in removed_ids {
        super::weather_store::evict_weather_cache_for_location(&removed_id);
    }
    save_to_cache();
}

fn format_location_name(name: &str, admin1: Option<&str>, country: Option<&str>) -> String {
    match (admin1, country) {
        (Some(a), Some(c)) => format!("{}, {}, {}", name, a, c),
        (None, Some(c)) => format!("{}, {}", name, c),
        (Some(a), None) => format!("{}, {}", name, a),
        _ => name.to_string(),
    }
}
