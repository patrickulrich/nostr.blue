//! The directory joins public records by canonical OSM identity. A nearby name
//! is only a fallback for records that do not already identify another POI.
use nostrblue_protocol::CompactSortExt;
use super::places::{self, BtcMapPlace, Place, PlaceAddress};
use crate::{
    platform::http,
    stores::{nostr_client, places_store, settings_store},
};
use dioxus::prelude::ReadableExt;
use universal_time::Instant;
use nostr_sdk::prelude::{Event, Filter, Kind, PublicKey, SingleLetterTag};
use nostrblue_protocol::places::{Bounds, OsmId, PlaceReview, Point, visible_geohash_cells};
use nostrblue_services_api::btcmap::{Client, Details};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{LazyLock, Mutex},
};

pub fn client() -> Result<Client, String> {
    Client::new(&settings_store::SETTINGS.peek().maps.btcmap_url)
}
impl Place {
    pub fn point(&self) -> Point {
        Point {
            lat: self.coordinates[1],
            lon: self.coordinates[0],
        }
    }
    pub fn osm(&self) -> Option<OsmId> {
        self.osm_ref.as_ref()?.parse().ok()
    }
    pub fn coordinate(&self) -> Option<String> {
        (!self.pubkey.is_empty()).then(|| format!("37515:{}:{}", self.pubkey, self.d_tag))
    }
    pub fn distance(&self, p: Point) -> f64 {
        places::haversine_km(p.lat, p.lon, self.coordinates[1], self.coordinates[0])
    }
    pub fn street_address(&self) -> String {
        let Some(a) = &self.address else {
            return String::new();
        };
        [&a.street, &a.city, &a.state, &a.postcode, &a.country]
            .into_iter()
            .filter_map(|s| s.as_deref())
            .collect::<Vec<_>>()
            .join(", ")
    }
    pub fn fill(&mut self, other: &Self) {
        if self.name.is_empty() {
            self.name.clone_from(&other.name)
        }
        macro_rules! fill {($($field:ident),*)=>{$(if self.$field.is_none(){self.$field.clone_from(&other.$field)})*}}
        fill!(
            osm_ref,
            address,
            phone,
            website,
            amenity,
            opening_hours,
            timezone,
            wheelchair,
            description,
            cuisine,
            btcmap_match,
            lud16,
            logo_url,
            storefront_coord
        );
        if self.photos.is_empty() {
            self.photos.clone_from(&other.photos)
        }
        if self.payment_methods.is_empty() {
            self.payment_methods.clone_from(&other.payment_methods)
        }
    }
}
pub fn photos(tags: &[Vec<String>]) -> impl Iterator<Item = &str> {
    tags.iter()
        .filter_map(|tag| tag.iter().find_map(|s| s.strip_prefix("url ")))
        .map(str::trim)
        .filter(|s| crate::utils::validation::is_public_media_url(s))
}
pub fn merchant_place(row: &BtcMapPlace) -> Option<Place> {
    let osm = row.osm_id.as_ref()?.parse::<OsmId>().ok()?.to_string();
    let point = Point::new(row.lat, row.lon)?;
    Some(Place {
        id: osm.clone(),
        osm_ref: Some(osm),
        coordinates: [point.lon, point.lat],
        name: row.name.clone().unwrap_or_default(),
        btcmap_match: Some(row.clone()),
        ..Default::default()
    })
}
pub fn from_details(info: &Details) -> Option<Place> {
    let mut p = merchant_place(&info.merchant)?;
    p.opening_hours = info.opening_hours.clone();
    p.timezone = info.timezone.clone();
    p.logo_url = info.image.clone();
    p.phone = info.phone.clone();
    p.website = info.website.clone();
    p.cuisine = info.cuisine.clone();
    p.description = info.description.clone();
    p.wheelchair = info.wheelchair.clone();
    p.address = info.address.clone().map(|a| PlaceAddress {
        street: Some(a),
        ..Default::default()
    });
    Some(p)
}
#[cfg(test)]
pub fn merge(center: Point, rows: impl IntoIterator<Item = Place>) -> Vec<Place> {
    merge_within(center, 5.0, rows)
}
pub fn merge_within(
    center: Point,
    radius_km: f64,
    rows: impl IntoIterator<Item = Place>,
) -> Vec<Place> {
    let mut places: Vec<Place> = Vec::new();
    let mut index = HashMap::new();
    for row in rows {
        if row.deleted || row.distance(center) > radius_km {
            continue;
        }
        let osm = row.osm();
        let existing = osm
            .as_ref()
            .and_then(|id| index.get(id).copied())
            .or_else(|| {
                places.iter().position(|p| {
                    (osm.is_none() || p.osm_ref.is_none())
                        && !row.name.trim().is_empty()
                        && p.name.trim().eq_ignore_ascii_case(row.name.trim())
                        && p.distance(row.point()) < 0.03
                })
            });
        let i = existing.unwrap_or(places.len());
        if let Some(id) = osm {
            index.insert(id, i);
        }
        if let Some(old) = places.get_mut(i) {
            old.fill(&row)
        } else {
            places.push(row)
        }
    }
    places.retain(|p| !p.name.is_empty());
    places.sort_compact_by(|a, b| a.distance(center).total_cmp(&b.distance(center)));
    places
}
pub async fn nearby(center: Point, radius_km: f64) -> Result<(), String> {
    let b = bounds(center, radius_km);
    let zoom = if radius_km > 15.0 { 10 } else { 11 };
    let cells = visible_geohash_cells(b, zoom)
        .ok_or("Invalid location")?
        .cells;
    let missing = cells
        .into_iter()
        .filter(|s| !places_store::is_geohash_fetched(s))
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        let rows = places::fetch_places_for_cells(missing).await?;
        for row in rows {
            places_store::merge_place(row)
        }
    }
    Ok(())
}
fn bounds(p: Point, radius_km: f64) -> Bounds {
    let r = radius_km.clamp(2.0, 25.0);
    let dy = r / 111.0;
    let dx = dy / p.lat.to_radians().cos().max(0.01);
    Bounds {
        south: (p.lat - dy).max(-90.),
        north: (p.lat + dy).min(90.),
        west: (p.lon - dx).max(-180.),
        east: (p.lon + dx).min(180.),
    }
}
type Cache = HashMap<String, (Instant, Vec<Place>)>;
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);
pub fn clear_cache() {
    if let Ok(mut c) = CACHE.lock() {
        c.clear()
    }
}
fn number(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.parse().ok())
}
fn parse_poi(v: &Value) -> Option<Place> {
    let search = v.get("osm_type").is_some();
    let (kind, id, tags, point) = if search {
        (&v["osm_type"], &v["osm_id"], &v["extratags"], v)
    } else {
        (
            &v["type"],
            &v["id"],
            &v["tags"],
            v.get("center").unwrap_or(v),
        )
    };
    let osm = format!("{}:{}", kind.as_str()?, id.as_u64()?)
        .parse::<OsmId>()
        .ok()?
        .to_string();
    let p = Point::new(number(&point["lat"])?, number(&point["lon"])?)?;
    let get = |key: &str| tags[key].as_str().map(str::to_string);
    let addr =
        |key: &str, alt: &str| get(key).or_else(|| v["address"][alt].as_str().map(String::from));
    let street =
        addr("addr:street", "road").map(|street| match addr("addr:housenumber", "house_number") {
            Some(n) => format!("{n} {street}"),
            None => street,
        });
    let address = PlaceAddress {
        street,
        city: addr("addr:city", "city"),
        state: addr("addr:state", "state"),
        postcode: addr("addr:postcode", "postcode"),
        country: addr("addr:country", "country"),
    };
    Some(Place {
        id: osm.clone(),
        osm_ref: Some(osm),
        name: get("name")
            .or_else(|| v["name"].as_str().map(String::from))
            .unwrap_or_default(),
        coordinates: [p.lon, p.lat],
        amenity: ["amenity", "shop", "tourism", "leisure"]
            .into_iter()
            .find_map(get)
            .or_else(|| {
                search
                    .then(|| v["type"].as_str().map(String::from))
                    .flatten()
            }),
        address: (address != PlaceAddress::default()).then_some(address),
        phone: get("phone").or_else(|| get("contact:phone")),
        website: get("website").or_else(|| get("contact:website")),
        opening_hours: get("opening_hours"),
        timezone: get("timezone"),
        wheelchair: get("wheelchair"),
        cuisine: get("cuisine"),
        description: get("description"),
        logo_url: get("image"),
        ..Default::default()
    })
}
async fn request(url: &str, params: &[(&str, &str)]) -> Result<Vec<Place>, String> {
    let key = format!("{url}{params:?}");
    if let Ok(c) = CACHE.lock()
        && let Some((t, rows)) = c.get(&key)
        && t.elapsed().as_secs() < 900
    {
        return Ok(rows.clone());
    }
    let req = http::http_client()
        .map_err(|e| e.to_string())?
        .get(url)
        .query(params);
    let res = http::send_with_timeout(req, "Places")
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?;
    let json = http::read_response_json_bounded::<Value>(res, 5 << 20)
        .await
        .map_err(|e| e.to_string())?;
    let rows = json
        .get("elements")
        .unwrap_or(&json)
        .as_array()
        .ok_or("Invalid OSM response")?
        .iter()
        .filter_map(parse_poi)
        .collect::<Vec<_>>();
    if let Ok(mut c) = CACHE.lock() {
        if c.len() >= 16
            && let Some(oldest) = c.iter().min_by_key(|(_, v)| v.0).map(|(k, _)| k.clone())
        {
            c.remove(&oldest);
        }
        c.insert(key, (Instant::now(), rows.clone()));
    }
    Ok(rows)
}
const OVERPASS: &str = "https://overpass-api.de/api/interpreter";
pub fn cached_poi(id: &OsmId) -> Option<Place> {
    let cache = CACHE.lock().ok()?;
    cache
        .values()
        .filter(|(t, _)| t.elapsed().as_secs() < 900)
        .filter_map(|(t, rows)| Some((t, rows.iter().find(|p| p.osm().as_ref() == Some(id))?)))
        .max_by_key(|(t, _)| *t)
        .map(|(_, p)| p.clone())
}
pub async fn lookup_many(ids: &[OsmId]) -> Vec<Place> {
    if ids.is_empty() {
        return vec![];
    }
    let mut query = String::from("[out:json][timeout:12];(");
    for id in ids {
        let canonical = id.to_string();
        let (kind, n) = canonical[4..]
            .split_once(':')
            .expect("canonical OSM identity");
        query.push_str(&format!("{kind}({n});"));
    }
    query.push_str(");out center;");
    request(OVERPASS, &[("data", &query)])
        .await
        .unwrap_or_default()
}
pub async fn lookup(osm: &OsmId) -> Option<Place> {
    lookup_many(std::slice::from_ref(osm))
        .await
        .into_iter()
        .find(|p| p.osm().as_ref() == Some(osm))
}
pub async fn search(
    center: Point,
    radius_km: f64,
    category: Option<String>,
    term: String,
) -> Result<Vec<Place>, String> {
    let b = bounds(center, radius_km);
    if !term.is_empty() {
        let view = format!("{:.5},{:.5},{:.5},{:.5}", b.west, b.north, b.east, b.south);
        return request(
            "https://nominatim.openstreetmap.org/search",
            &[
                ("q", &term),
                ("format", "jsonv2"),
                ("bounded", "1"),
                ("addressdetails", "1"),
                ("extratags", "1"),
                ("viewbox", &view),
                ("limit", "40"),
            ],
        )
        .await;
    }
    let value = category
        .as_deref()
        .filter(|c| places::AMENITY_CATEGORIES.iter().any(|(k, _)| k == c))
        .map(|c| format!("^{c}$"))
        .unwrap_or_else(|| ".".into());
    let query = format!(
        r#"[out:json][timeout:12];nwr({:.5},{:.5},{:.5},{:.5})["name"][~"^(amenity|shop|tourism|leisure)$"~"{value}"];out center 250;"#,
        b.south, b.west, b.north, b.east
    );
    request(OVERPASS, &[("data", &query)]).await
}

pub type Reviews = BTreeMap<PublicKey, PlaceReview>;
pub async fn reviews(places: &[Place]) -> Result<HashMap<String, Reviews>, String> {
    let mut filters = vec![];
    let coords: Vec<_> = places.iter().filter_map(Place::coordinate).collect();
    let osm: Vec<_> = places
        .iter()
        .filter_map(Place::osm)
        .map(|id| id.to_string())
        .collect();
    for (tag, values) in [('a', coords), ('i', osm.clone()), ('d', osm)] {
        if !values.is_empty() {
            filters.push(
                Filter::new()
                    .kinds([Kind::Custom(31555), Kind::Custom(38381)])
                    .custom_tags(SingleLetterTag::from_char(tag).unwrap(), values)
                    .limit(1500),
            )
        }
    }
    if filters.is_empty() {
        return Ok(HashMap::new());
    }
    let events = nostr_client::fetch(filters, nostr_client::FetchProfile::Ui)
        .await
        .map_err(|e| e.to_string())?;
    Ok(group_reviews(places, &events))
}
fn group_reviews(places: &[Place], events: &[Event]) -> HashMap<String, Reviews> {
    let mut groups: HashMap<String, Vec<&Event>> = HashMap::new();
    for event in events {
        if let Some(review) = PlaceReview::parse(event) {
            for key in review
                .coordinate
                .into_iter()
                .chain(review.osm.map(|id| id.to_string()))
            {
                groups.entry(key).or_default().push(event);
            }
        }
    }
    places
        .iter()
        .map(|p| {
            let targets = p
                .coordinate()
                .into_iter()
                .chain(p.osm().map(|id| id.to_string()));
            (
                p.id.clone(),
                PlaceReview::latest(targets.filter_map(|k| groups.get(&k)).flatten().copied()),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr_sdk::prelude::{EventBuilder, Keys, Tag, Timestamp};
    use serde_json::json;

    #[test]
    fn canonical_join_preserves_nostr_and_keeps_distinct_neighbors() {
        let merchant=serde_json::from_value::<BtcMapPlace>(json!({"id":8,"lat":41.,"lon":-72.,"name":"Coffee","osm_id":"node:8","osm:payment:lightning":"yes"})).unwrap();
        let mut published = Place {
            id: "signed".into(),
            name: "Coffee".into(),
            osm_ref: Some("N8".into()),
            coordinates: [-72., 41.],
            ..Default::default()
        };
        let other = parse_poi(
            &json!({"id":9,"type":"way","center":{"lat":41.,"lon":-72.},"tags":{"name":"Coffee"}}),
        )
        .unwrap();
        let p = published.point();
        let m = merchant_place(&merchant).unwrap();
        let rows = merge(p, [published.clone(), m.clone(), other]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "signed");
        assert_eq!(
            rows[0].btcmap_match.as_ref().unwrap().payments().next(),
            Some("Lightning")
        );
        published.osm_ref = None;
        assert_eq!(merge(p, [published.clone(), m.clone()]).len(), 1);
        published.coordinates[1] += 0.001;
        assert_eq!(merge(p, [published, m]).len(), 2);
    }
    #[test]
    fn directory_search_accepts_string_coordinates_and_rejects_invalid_data() {
        let mut v = json!({"osm_type":"relation","osm_id":44,"lat":"42.5","lon":"-71","type":"cafe","name":"Coffee","address":{"road":"Main","house_number":"13"},"extratags":{"opening_hours":"24/7"}});
        let p = parse_poi(&v).unwrap();
        assert_eq!(p.coordinates, [-71., 42.5]);
        assert_eq!(p.street_address(), "13 Main");
        assert_eq!(places::open_now(&p), Some(true));
        v["lat"] = json!("NaN");
        assert!(parse_poi(&v).is_none());
    }
    #[test]
    fn reviews_use_newest_per_author_per_business_across_anchors() {
        let keys = Keys::generate();
        let a = Place {
            id: "one".into(),
            pubkey: keys.public_key().to_hex(),
            d_tag: "cafe".into(),
            osm_ref: Some("N1".into()),
            ..Default::default()
        };
        let b = Place {
            id: "two".into(),
            osm_ref: Some("W2".into()),
            ..Default::default()
        };
        let old = |id: &str| {
            EventBuilder::new(Kind::Custom(38381), "old")
                .custom_created_at(Timestamp::from_secs(1))
                .tags([Tag::identifier(id), Tag::custom("rating", ["3"])])
                .finalize(&keys)
                .unwrap()
        };
        let fresh = PlaceReview {
            coordinate: a.coordinate(),
            osm: a.osm(),
            rating: 1.,
            aspects: Default::default(),
            photos: vec![],
            text: "good".into(),
        }
        .builder(None)
        .unwrap()
        .finalize(&keys)
        .unwrap();
        let grouped = group_reviews(&[a, b], &[old("osm:node:1"), fresh, old("osm:way:2")]);
        assert_eq!(grouped["one"].len(), 1);
        assert_eq!(grouped["one"][&keys.public_key()].rating, 1.);
        assert_eq!(grouped["two"][&keys.public_key()].rating, 0.6);
    }
}
