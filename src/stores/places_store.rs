use crate::services::places::{BtcMapPlace, Place};
use dioxus::prelude::*;
use std::collections::{HashMap, HashSet};

use nostrblue_protocol::places::OsmId;
pub static PLACES: GlobalSignal<Vec<Place>> = Signal::global(Vec::new);
pub static BTCMAP_PLACES: GlobalSignal<HashMap<OsmId, BtcMapPlace>> = Signal::global(HashMap::new);
pub static USER_LOCATION: GlobalSignal<Option<(f64, f64)>> = Signal::global(|| None);
pub static VIEWPORT: GlobalSignal<Option<(f64, f64, f64)>> = Signal::global(|| None);
pub static FETCHED_GEOHASHES: GlobalSignal<HashSet<String>> = Signal::global(HashSet::new);

const MAX_CACHED_PLACES: usize = 2_000;
const MAX_FETCHED_GEOHASHES: usize = 500;

pub fn merge_place(mut place: Place) {
    place.btcmap_match = matched(&place, &BTCMAP_PLACES.peek());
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
        places.sort_by(|a, b| {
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
            FETCHED_GEOHASHES.write().clear();
        }
        trim_places_vec(&mut places, max_places, viewport);
    }
    if max_places == 0 {
        BTCMAP_PLACES.write().clear();
        FETCHED_GEOHASHES.write().clear();
    } else {
        let mut geohashes = FETCHED_GEOHASHES.write();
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
    *BTCMAP_PLACES.write() = index;
}

pub fn mark_geohash_fetched(prefix: &str) {
    let mut geohashes = FETCHED_GEOHASHES.write();
    if geohashes.len() >= MAX_FETCHED_GEOHASHES && !geohashes.contains(prefix) {
        geohashes.clear();
    }
    geohashes.insert(prefix.to_string());
}

pub fn is_geohash_fetched(prefix: &str) -> bool {
    FETCHED_GEOHASHES.peek().contains(prefix)
}
