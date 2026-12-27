use crate::stores::nostr_client;
use crate::utils::event::{build_naddr, tag_value};
use nostr_sdk::prelude::{Event, Filter, Kind, SingleLetterTag};

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const PLACES_KIND: u16 = 37515;

pub const AMENITY_CATEGORIES: &[(&str, &str)] = &[
    ("restaurant", "Restaurant"),
    ("cafe", "Cafe"),
    ("bar", "Bar"),
    ("fast_food", "Fast Food"),
    ("bakery", "Bakery"),
    ("pub", "Pub"),
    ("hotel", "Hotel"),
    ("hostel", "Hostel"),
    ("supermarket", "Supermarket"),
    ("convenience_store", "Convenience Store"),
    ("fuel", "Gas Station"),
    ("pharmacy", "Pharmacy"),
    ("bank", "Bank"),
    ("atm", "ATM"),
    ("parking", "Parking"),
    ("gym", "Gym"),
    ("fitness_centre", "Fitness"),
    ("hospital", "Hospital"),
    ("clinic", "Clinic"),
    ("library", "Library"),
    ("school", "School"),
    ("university", "University"),
    ("museum", "Museum"),
    ("theatre", "Theater"),
    ("cinema", "Cinema"),
    ("place_of_worship", "Place of Worship"),
    ("park", "Park"),
    ("post_office", "Post Office"),
    ("police", "Police"),
    ("fire_station", "Fire Station"),
    ("laundry", "Laundry"),
    ("hairdresser", "Hairdresser"),
    ("dentist", "Dentist"),
    ("doctors", "Doctor"),
    ("veterinary", "Veterinary"),
    ("car_rental", "Car Rental"),
    ("car_repair", "Car Repair"),
    ("marketplace", "Marketplace"),
];

pub fn amenity_display_name(amenity: &str) -> &str {
    AMENITY_CATEGORIES
        .iter()
        .find(|(key, _)| *key == amenity)
        .map(|(_, label)| *label)
        .unwrap_or(amenity)
}

pub fn format_distance_km(km: f64) -> String {
    if km < 1.0 {
        format!("{:.0} m", km * 1000.0)
    } else if km < 100.0 {
        format!("{:.1} km", km)
    } else {
        format!("{:.0} km", km)
    }
}

pub fn place_naddr(pubkey: &str, d_tag: &str) -> String {
    build_naddr(PLACES_KIND, pubkey, d_tag)
        .unwrap_or_else(|| format!("{}:{}:{}", PLACES_KIND, pubkey, d_tag))
}

fn dedup_places(places: Vec<Place>) -> Vec<Place> {
    let mut seen = HashMap::<String, Place>::new();
    for place in places {
        let key = format!("{}:{}", place.pubkey, place.d_tag);
        match seen.get(&key) {
            Some(existing) if existing.created_at >= place.created_at => {}
            _ => {
                seen.insert(key, place);
            }
        }
    }
    seen.into_values().collect()
}

pub fn haversine_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    const R: f64 = 6371.0;
    let dlat = (lat2 - lat1).to_radians();
    let dlon = (lon2 - lon1).to_radians();
    let a = (dlat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (dlon / 2.0).sin().powi(2);
    R * 2.0 * a.sqrt().asin()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PlaceAddress {
    pub street: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub postcode: Option<String>,
    pub country: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Place {
    pub id: String,
    pub pubkey: String,
    pub d_tag: String,
    pub name: String,
    pub description: Option<String>,
    pub amenity: Option<String>,
    pub phone: Option<String>,
    pub website: Option<String>,
    pub logo_url: Option<String>,
    pub opening_hours: Option<String>,
    #[serde(default)]
    pub timezone: Option<String>,
    pub wheelchair: Option<String>,
    pub address: Option<PlaceAddress>,
    pub osm_ref: Option<String>,
    pub geohashes: Vec<String>,
    pub coordinates: [f64; 2],
    pub geojson: String,
    pub created_at: u64,
    pub deleted: bool,
    pub btcmap_match: Option<BtcMapPlace>,
    #[serde(default)]
    pub photos: Vec<Vec<String>>,
    #[serde(default)]
    pub lud16: Option<String>,
    #[serde(default)]
    pub cuisine: Option<String>,
    #[serde(default)]
    pub storefront_coord: Option<String>,
    #[serde(default)]
    pub payment_methods: Vec<String>,
}

pub use nostrblue_services_api::btcmap::Merchant as BtcMapPlace;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct GeoJsonFeature {
    #[serde(rename = "type")]
    type_field: Option<String>,
    geometry: Option<GeoJsonGeometry>,
    properties: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct GeoJsonFeatureCollection {
    features: Option<Vec<GeoJsonFeature>>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct GeoJsonGeometry {
    #[serde(rename = "type")]
    type_field: Option<String>,
    coordinates: Option<serde_json::Value>,
}

fn extract_point_coords(geom: &GeoJsonGeometry) -> Option<[f64; 2]> {
    if let Some(ref gtype) = geom.type_field
        && !gtype.eq_ignore_ascii_case("Point")
    {
        return None;
    }
    let coords = geom.coordinates.as_ref()?;
    let (lng, lat) = if let Some(arr) = coords.as_array() {
        if arr.len() < 2 {
            return None;
        }
        (arr[0].as_f64()?, arr[1].as_f64()?)
    } else {
        let obj = coords.as_object()?;
        (obj.get("lng")?.as_f64()?, obj.get("lat")?.as_f64()?)
    };
    if lng.is_finite()
        && lat.is_finite()
        && (-180.0..=180.0).contains(&lng)
        && (-90.0..=90.0).contains(&lat)
    {
        Some([lng, lat])
    } else {
        None
    }
}

pub fn parse_place(event: &Event) -> Option<Place> {
    let content = &event.content;
    let mut coordinates = None::<[f64; 2]>;

    if let Ok(fc) = serde_json::from_str::<GeoJsonFeatureCollection>(content)
        && let Some(features) = &fc.features
    {
        for feature in features {
            let Some(geom) = &feature.geometry else {
                continue;
            };
            if let Some(coords) = extract_point_coords(geom) {
                coordinates = Some(coords);
                break;
            }
        }
    }

    if coordinates.is_none()
        && let Ok(feature) = serde_json::from_str::<GeoJsonFeature>(content)
        && let Some(geom) = &feature.geometry
    {
        coordinates = extract_point_coords(geom);
    }

    coordinates?;

    let d_tag = event.tags.identifier().unwrap_or_default();

    let mut name = non_empty_tag_value(event, "name").unwrap_or_default();
    let mut amenity = non_empty_tag_value(event, "amenity");
    if amenity.is_none() {
        amenity = non_empty_tag_value(event, "shop");
    }
    if amenity.is_none() {
        amenity = non_empty_tag_value(event, "tourism");
    }
    if amenity.is_none() {
        amenity = non_empty_tag_value(event, "leisure");
    }
    if amenity.is_none() {
        amenity = non_empty_tag_value(event, "office");
    }
    let mut phone = non_empty_tag_value(event, "phone");
    let mut website = non_empty_tag_value(event, "website");
    let mut opening_hours = non_empty_tag_value(event, "opening_hours");
    let mut logo_url = non_empty_tag_value(event, "logo_url");
    let wheelchair = non_empty_tag_value(event, "wheelchair");
    let mut osm_ref = event
        .tags
        .iter()
        .filter_map(|tag| {
            let t = tag.as_slice();
            (t.first()?.as_str() == "i")
                .then_some(t.get(1)?)?
                .parse::<nostrblue_protocol::places::OsmId>()
                .ok()
        })
        .next()
        .map(|id| id.to_string());
    if osm_ref.is_none() {
        osm_ref = get_tag_value_with_third(event, "r", "osm_ref");
    }

    let mut street = non_empty_tag_value(event, "addr:street");
    let mut city = non_empty_tag_value(event, "addr:city");
    let state = non_empty_tag_value(event, "addr:state");
    let postcode = non_empty_tag_value(event, "addr:postcode");
    let mut country = non_empty_tag_value(event, "addr:country");
    if country.is_none() {
        country = non_empty_tag_value(event, "country");
    }

    let description = non_empty_tag_value(event, "alt");

    let g_tag = SingleLetterTag::from_char('g').unwrap();
    let geohashes: Vec<String> = event
        .tags
        .iter()
        .filter(|t| t.single_letter_tag() == Some(g_tag))
        .filter_map(|t| t.content().map(|s| s.to_string()))
        .collect();

    if name.is_empty()
        && let Ok(feature) = serde_json::from_str::<GeoJsonFeature>(content)
        && let Some(props) = &feature.properties
    {
        if let Some(n) = props.get("name").and_then(|v| v.as_str()) {
            name = n.to_string();
        }
        if amenity.is_none() {
            amenity = props
                .get("type")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
        }
        if phone.is_none() {
            phone = props
                .get("phone")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
        }
        if website.is_none() {
            website = props
                .get("website")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
        }
        if opening_hours.is_none() {
            opening_hours = props
                .get("hours")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
        }
        if logo_url.is_none() {
            logo_url = props
                .get("logo_url")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
        }
        if (street.is_none() || city.is_none())
            && let Some(addr) = props.get("address")
        {
            if street.is_none() {
                street = addr
                    .get("street-address")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
            }
            if city.is_none() {
                city = addr
                    .get("locality")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
            }
        }
    }

    let address = if street.is_some()
        || city.is_some()
        || state.is_some()
        || postcode.is_some()
        || country.is_some()
    {
        Some(PlaceAddress {
            street,
            city,
            state,
            postcode,
            country,
        })
    } else {
        None
    };

    let [lon, lat] = coordinates?;
    nostrblue_protocol::places::Point::new(lat, lon)?;
    Some(Place {
        id: event.id.to_hex(),
        pubkey: event.pubkey.to_hex(),
        d_tag,
        name,
        description,
        amenity,
        phone,
        website,
        logo_url,
        opening_hours,
        timezone: non_empty_tag_value(event, "timezone"),
        wheelchair,
        address,
        osm_ref,
        geohashes,
        coordinates: coordinates?,
        geojson: content.clone(),
        created_at: event.created_at.as_secs(),
        deleted: false,
        btcmap_match: None,
        photos: event
            .tags
            .iter()
            .map(|t| t.as_slice())
            .filter(|t| t.first().is_some_and(|v| v == "imeta"))
            .map(|t| t[1..].to_vec())
            .collect(),
        lud16: non_empty_tag_value(event, "lud16"),
        cuisine: non_empty_tag_value(event, "cuisine"),
        storefront_coord: nostrblue_protocol::places::extract_storefront_coordinate(event),
        payment_methods: nostrblue_protocol::places::extract_payment_methods(event),
    })
}

/// The value of the first `key` tag; an empty one is no value.
fn non_empty_tag_value(event: &Event, key: &str) -> Option<String> {
    tag_value(event, key).filter(|value| !value.is_empty())
}

fn get_tag_value_with_third(event: &Event, key: &str, _third: &str) -> Option<String> {
    event
        .tags
        .iter()
        .find(|t| {
            let slice = t.as_slice();
            slice.first().map(|s| s.as_str()) == Some(key)
                && slice.get(2).map(|s| s.as_str()) == Some(_third)
        })
        .and_then(|t| t.as_slice().get(1).cloned())
}

pub async fn fetch_places_for_cells(cells: Vec<String>) -> Result<Vec<Place>, String> {
    let filter = Filter::new()
        .kind(Kind::Custom(PLACES_KIND))
        .custom_tags(SingleLetterTag::from_char('g').unwrap(), cells.clone())
        .limit(1500);
    let events = nostr_client::fetch(filter, nostr_client::FetchProfile::Ui)
        .await
        .map_err(|e| e.to_string())?;
    if events.len() < 1500 {
        for cell in cells {
            crate::stores::places_store::mark_geohash_fetched(&cell)
        }
    }
    Ok(dedup_places(
        events.iter().filter_map(parse_place).collect(),
    ))
}

pub fn open_now(p: &Place) -> Option<bool> {
    open_at_offset(p, 0)
}

/// Evaluate whether `p` is open at `now + offset_secs` in the place's local timezone.
pub fn open_at_offset(p: &Place, offset_secs: i64) -> Option<bool> {
    let hours = p.opening_hours.as_deref()?;
    if hours.trim() == "24/7" {
        return Some(true);
    }
    let target_ts = (crate::platform::timestamp::now_secs() as i64).saturating_add(offset_secs);
    let target_utc = chrono::DateTime::from_timestamp(target_ts, 0)?;
    let local = p
        .timezone
        .as_deref()
        .and_then(|zone| crate::platform::timezone::zoned_parts_from_utc(target_ts, zone))
        .and_then(|parts| parts.naive_datetime())
        .unwrap_or_else(|| target_utc.with_timezone(&chrono::Local).naive_local());
    nostrblue_protocol::places::is_place_open(hours, Some(local))
}

/// Build a canonical NBIP-01 [`PinReference`] for any place (signed Nostr `37515` or OSM POI).
pub fn place_pin_reference(p: &Place) -> Option<crate::stores::pin_boards_store::PinReference> {
    if let Some(coord) = p.coordinate() {
        return Some(crate::stores::pin_boards_store::PinReference::Coordinate {
            address: coord,
            relay_hint: None,
        });
    }
    if let Some(osm) = p.osm() {
        let raw = osm.to_string();
        if let Some(suffix) = raw.strip_prefix("osm:") {
            let url_str = format!("https://www.openstreetmap.org/{}", suffix.replace(':', "/"));
            if let Ok(url) = nostr_sdk::prelude::Url::parse(&url_str) {
                return Some(crate::stores::pin_boards_store::PinReference::External {
                    content: crate::utils::nip73::ExternalContentId::Url(url),
                    hint: None,
                });
            }
        }
    }
    p.point().hash(8).map(|gh| {
        crate::stores::pin_boards_store::PinReference::External {
            content: crate::utils::nip73::ExternalContentId::Geohash(gh),
            hint: None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_place(hours: Option<&str>, tz: Option<&str>) -> Place {
        Place {
            name: "Test".into(),
            opening_hours: hours.map(String::from),
            timezone: tz.map(String::from),
            ..Default::default()
        }
    }

    #[test]
    fn open_now_falls_back_to_local_time_when_timezone_missing() {
        assert_eq!(open_now(&sample_place(Some("24/7"), None)), Some(true));
        assert_eq!(
            open_now(&sample_place(Some("Mo-Su 00:00-24:00"), None)),
            Some(true)
        );
        assert_eq!(
            open_now(&sample_place(Some("Mo-Su off"), None)),
            Some(false)
        );
        assert_eq!(open_now(&sample_place(None, None)), None);
    }
}
