use nostrblue_protocol::CompactSortExt;
use crate::services::places::{BtcMapPlace, Place};
use dioxus::prelude::*;
use std::collections::{HashMap, HashSet};

use nostrblue_protocol::places::OsmId;
use nostrblue_services_api::btcmap::{Catalog, Client, Details};
use std::sync::{Arc, LazyLock, RwLock};
pub static PLACES: GlobalSignal<Vec<Place>> = Signal::global(Vec::new);
static BTCMAP_PLACES_CACHE: LazyLock<RwLock<HashMap<OsmId, BtcMapPlace>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));
pub static BTCMAP_CATALOG: GlobalSignal<Arc<Catalog>> = Signal::global(|| Arc::new(Catalog::default()));
pub static BTCMAP_CATALOG_KEY: GlobalSignal<String> = Signal::global(String::new);
pub static BTCMAP_LAST_SYNC_SECS: GlobalSignal<u64> = Signal::global(|| 0);
pub static VIEWPORT: GlobalSignal<Option<(f64, f64, f64)>> = Signal::global(|| None);

pub const LEGACY_PLACES_LOCATION_KEY: &str = "nostr_blue_places_location";
pub const LEGACY_PLACES_CITY_KEY: &str = "nostr_blue_places_city";

/// Canonical storage scope for `/places` cached location keys (`{pk_lower}` or `"guest"`).
pub fn places_storage_scope_for(pubkey: Option<&str>) -> String {
    pubkey
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "guest".to_string())
}

pub fn places_location_storage_key(pubkey: Option<&str>) -> String {
    format!(
        "{LEGACY_PLACES_LOCATION_KEY}:{}",
        places_storage_scope_for(pubkey)
    )
}

pub fn places_city_storage_key(pubkey: Option<&str>) -> String {
    format!(
        "{LEGACY_PLACES_CITY_KEY}:{}",
        places_storage_scope_for(pubkey)
    )
}

/// Reset account-scoped Places viewport coordinates and persisted location/city keys on logout.
pub fn reset_account_state() {
    if dioxus::core::Runtime::try_current().is_some() {
        let active_pk = crate::stores::auth_store::AUTH_STATE.peek().pubkey.clone();
        if let Some(ref pk) = active_pk {
            let _ = crate::platform::storage::delete(&places_location_storage_key(Some(pk)));
            let _ = crate::platform::storage::delete(&places_city_storage_key(Some(pk)));
        }
        *VIEWPORT.write() = None;
    }
    // Always wipe guest-scoped and legacy unscoped location/city keys so GPS
    // coordinates cannot leak across Guest <-> Account or Account A -> Account B.
    let _ = crate::platform::storage::delete(&places_location_storage_key(None));
    let _ = crate::platform::storage::delete(&places_city_storage_key(None));
    let _ = crate::platform::storage::delete(LEGACY_PLACES_LOCATION_KEY);
    let _ = crate::platform::storage::delete(LEGACY_PLACES_CITY_KEY);
}
static FETCHED_GEOHASHES_CACHE: LazyLock<RwLock<HashSet<String>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

pub fn btcmap_place_by_osm(osm: &OsmId) -> Option<BtcMapPlace> {
    BTCMAP_PLACES_CACHE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(osm)
        .cloned()
}

const MAX_CACHED_PLACES: usize = 2_000;
const MAX_FETCHED_GEOHASHES: usize = 500;
const BTCMAP_SYNC_TTL_SECS: u64 = 600;

pub fn merge_place(mut place: Place) {
    {
        let idx = BTCMAP_PLACES_CACHE
            .read()
            .unwrap_or_else(|e| e.into_inner());
        place.btcmap_match = matched(&place, &idx);
    }
    let viewport = *VIEWPORT.peek();
    let mut places = PLACES.write();

    match places
        .iter_mut()
        .find(|p| p.pubkey == place.pubkey && p.d_tag == place.d_tag)
    {
        Some(existing) if existing.created_at >= place.created_at => {}
        Some(existing) => {
            *existing = place;
        }
        None => {
            places.push(place);
            if places.len() > MAX_CACHED_PLACES {
                trim_places_vec(&mut places, MAX_CACHED_PLACES, viewport);
            }
        }
    }
}

fn trim_places_vec(places: &mut Vec<Place>, max_places: usize, viewport: Option<(f64, f64, f64)>) {
    if places.len() <= max_places {
        return;
    }
    if let Some((vlat, vlng, _)) = viewport {
        places.sort_compact_by(|a, b| {
            let da = crate::services::places::haversine_km(
                vlat,
                vlng,
                a.coordinates[1],
                a.coordinates[0],
            );
            let db = crate::services::places::haversine_km(
                vlat,
                vlng,
                b.coordinates[1],
                b.coordinates[0],
            );
            da.total_cmp(&db)
        });
        places.truncate(max_places);
    } else {
        let excess = places.len() - max_places;
        places.drain(0..excess);
    }
}

/// Trim cached places and fetched-geohash tracking under memory pressure.
pub fn trim_places_caches(max_places: usize) {
    let viewport = *VIEWPORT.peek();
    {
        let mut places = PLACES.write();
        if places.len() > max_places {
            FETCHED_GEOHASHES_CACHE
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
        }
        trim_places_vec(&mut places, max_places, viewport);
    }
    if max_places == 0 {
        BTCMAP_PLACES_CACHE
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        *BTCMAP_CATALOG.write() = Arc::new(Catalog::default());
        BTCMAP_CATALOG_KEY.write().clear();
        *BTCMAP_LAST_SYNC_SECS.write() = 0;
        FETCHED_GEOHASHES_CACHE
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    } else {
        let mut geohashes = FETCHED_GEOHASHES_CACHE
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if geohashes.len() > MAX_FETCHED_GEOHASHES / 2 {
            geohashes.clear();
        }
    }
}

fn matched(place: &Place, index: &HashMap<OsmId, BtcMapPlace>) -> Option<BtcMapPlace> {
    index
        .get(&place.osm_ref.as_ref()?.parse::<OsmId>().ok()?)
        .cloned()
}
pub fn cross_ref_places_with_btcmap<'a>(rows: impl Iterator<Item = &'a BtcMapPlace>) {
    let index = rows
        .filter_map(|row| Some((row.osm_id.as_ref()?.parse::<OsmId>().ok()?, row.clone())))
        .collect();
    for place in PLACES.write().iter_mut() {
        place.btcmap_match = matched(place, &index);
    }
    *BTCMAP_PLACES_CACHE
        .write()
        .unwrap_or_else(|e| e.into_inner()) = index;
}

pub fn mark_geohash_fetched(prefix: &str) {
    let mut geohashes = FETCHED_GEOHASHES_CACHE
        .write()
        .unwrap_or_else(|e| e.into_inner());
    if geohashes.len() >= MAX_FETCHED_GEOHASHES && !geohashes.contains(prefix) {
        geohashes.clear();
    }
    geohashes.insert(prefix.to_string());
}

pub fn is_geohash_fetched(prefix: &str) -> bool {
    FETCHED_GEOHASHES_CACHE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains(prefix)
}

use super::map_cache as cache;

pub fn cached_merchant(id: u64) -> Option<BtcMapPlace> {
    BTCMAP_CATALOG.peek().merchants.get(&id).cloned()
}

pub fn merge_merchant_details(details: &Details) {
    merge_merchant_details_batch(std::slice::from_ref(details));
}

/// Merge a batch of hydrated BTCMap details into the shared catalog in a single pass.
pub fn merge_merchant_details_batch(items: &[Details]) {
    if items.is_empty() {
        return;
    }
    let mut next = (*BTCMAP_CATALOG.peek()).as_ref().clone();
    for details in items {
        next.merge_details(details);
    }
    let arc = Arc::new(next);
    cross_ref_places_with_btcmap(arc.merchants.values());
    *BTCMAP_CATALOG.write() = arc;
}

/// Local data first, shared across mounted surfaces with a TTL to avoid
/// redundant IndexedDB/SQLite reads and 30k-row re-clones on route changes.
pub fn use_merchants(base: String) -> (Signal<Arc<Catalog>>, Signal<String>) {
    let initial = {
        let key_ok = Client::new(&base)
            .ok()
            .is_some_and(|c| format!("{}/places", c.base()) == *BTCMAP_CATALOG_KEY.peek());
        if key_ok {
            BTCMAP_CATALOG.peek().clone()
        } else {
            Arc::new(Catalog::default())
        }
    };
    let mut catalog = use_signal(move || initial);
    let mut status = use_signal(|| {
        if catalog.peek().merchants.is_empty() {
            "Loading merchants…".to_string()
        } else {
            String::new()
        }
    });

    use_future(move || {
        let base = base.clone();
        async move {
            let Ok(client) = Client::new(&base) else {
                status.set("Check BTCMap URL in Settings".into());
                return;
            };
            let key = format!("{}/places", client.base());
            let now = crate::platform::timestamp::now_secs();
            if *BTCMAP_CATALOG_KEY.peek() == key
                && !BTCMAP_CATALOG.peek().merchants.is_empty()
                && now.saturating_sub(*BTCMAP_LAST_SYNC_SECS.peek()) < BTCMAP_SYNC_TTL_SECS
            {
                let shared = BTCMAP_CATALOG.peek().clone();
                catalog.set(shared);
                status.set(String::new());
                return;
            }
            let mut data = cache::read::<Catalog>(key.clone()).await;
            if data.is_none()
                && base.trim().is_empty()
                && let Ok(snapshot) = client.snapshot().await
            {
                let snapshot = Arc::new(snapshot);
                catalog.set(snapshot.clone());
                *BTCMAP_CATALOG.write() = snapshot.clone();
                *BTCMAP_CATALOG_KEY.write() = key.clone();
                cross_ref_places_with_btcmap(snapshot.merchants.values());
                let _ = cache::write(key.clone(), snapshot.clone()).await;
                data = Some(Arc::unwrap_or_clone(snapshot));
            } else if let Some(cached) = &data {
                let arc = Arc::new(cached.clone());
                catalog.set(arc.clone());
                *BTCMAP_CATALOG.write() = arc.clone();
                *BTCMAP_CATALOG_KEY.write() = key.clone();
                cross_ref_places_with_btcmap(arc.merchants.values());
            }
            let mut data = data.unwrap_or_default();
            if client.sync(&mut data).await.is_err() {
                status.set(
                    if data.merchants.is_empty() {
                        "Bitcoin pins unavailable"
                    } else {
                        "Showing cached merchants"
                    }
                    .into(),
                );
                return;
            }
            let data = Arc::new(data);
            catalog.set(data.clone());
            *BTCMAP_CATALOG.write() = data.clone();
            *BTCMAP_CATALOG_KEY.write() = key.clone();
            *BTCMAP_LAST_SYNC_SECS.write() = crate::platform::timestamp::now_secs();
            cross_ref_places_with_btcmap(data.merchants.values());
            status.set(if cache::write(key, data).await.is_err() {
                "Offline storage unavailable".into()
            } else {
                String::new()
            });
        }
    });
    (catalog, status)
}
