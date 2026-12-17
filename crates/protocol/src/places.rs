//! Geographic primitives and place wire formats. GeoJSON positions are [longitude, latitude].
use chrono::{Datelike, NaiveDateTime, Timelike};
use geohash::Coord;
use nostr::prelude::{Event, EventBuilder, Kind, Tag};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, str::FromStr};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Point {
    pub lat: f64,
    pub lon: f64,
}
impl Point {
    pub fn new(lat: f64, lon: f64) -> Option<Self> {
        ((-90.0..=90.).contains(&lat) && (-180.0..=180.).contains(&lon))
            .then_some(Self { lat, lon })
    }
    pub fn hash(self, len: usize) -> Option<String> {
        geohash::encode(
            Coord {
                x: self.lon,
                y: self.lat,
            },
            len,
        )
        .ok()
    }
    pub fn geo_tags(self) -> Vec<Tag> {
        let Some(hash) = self.hash(8) else {
            return vec![];
        };
        (1..=8)
            .rev()
            .map(|i| Tag::custom("g", [&hash[..i]]))
            .collect()
    }
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Bounds {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}
impl Bounds {
    pub fn decode(hash: &str) -> Option<Self> {
        if !(1..=12).contains(&hash.len()) || !hash.is_ascii() {
            return None;
        }
        let b = geohash::decode_bbox(hash).ok()?;
        Some(Self {
            west: b.min().x,
            east: b.max().x,
            south: b.min().y,
            north: b.max().y,
        })
    }
    fn span(self) -> f64 {
        if self.east < self.west {
            self.east + 360. - self.west
        } else {
            self.east - self.west
        }
    }
    pub fn center(self) -> Point {
        Point {
            lat: (self.north + self.south) / 2.,
            lon: (self.west + self.span() / 2. + 180.).rem_euclid(360.) - 180.,
        }
    }
}
#[derive(Debug)]
pub struct Coverage {
    pub cells: Vec<String>,
    pub complete: bool,
}
pub fn visible_geohash_cells(b: Bounds, zoom: u8) -> Option<Coverage> {
    let p = b.center();
    let precision = match zoom {
        0..=5 => 2,
        6..=8 => 3,
        9..=11 => 4,
        12..=14 => 5,
        _ => 6,
    };
    for len in (1..=precision).rev() {
        let hash = p.hash(len)?;
        let c = Bounds::decode(&hash)?;
        let dy = c.north - c.south;
        let dx = c.span();
        let inside = b.south >= c.south - dy
            && b.north <= c.north + dy
            && p.lon - b.span() / 2. >= c.west - dx
            && p.lon + b.span() / 2. <= c.east + dx;
        if !inside && len > 1 {
            continue;
        }
        let mut cells = vec![hash.clone()];
        // Offset cell centers explicitly at the poles where a full neighbor set may not exist.
        for y in -1..=1 {
            for x in -1..=1 {
                let lat = c.center().lat + f64::from(y) * dy;
                let lon = (c.center().lon + f64::from(x) * dx + 180.).rem_euclid(360.) - 180.;
                let delta = (lon - p.lon + 180.).rem_euclid(360.) - 180.;
                if lat + dy / 2. >= b.south
                    && lat - dy / 2. <= b.north
                    && delta.abs() <= (b.span() + dx) / 2.
                    && let Some(h) = Point::new(lat, lon).and_then(|p| p.hash(len))
                    && !cells.contains(&h)
                {
                    cells.push(h)
                }
            }
        }
        return Some(Coverage {
            cells,
            complete: inside,
        });
    }
    None
}

/// Caller supplies wall time in the place's timezone. Unknown rules remain unknown.
pub fn is_place_open(hours: &str, local: Option<NaiveDateTime>) -> Option<bool> {
    if hours.trim() == "24/7" {
        return Some(true);
    }
    let t = local?;
    let today = t.weekday().num_days_from_monday() as usize;
    let now = t.hour() * 60 + t.minute();
    let day = |d: &str| {
        ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
            .iter()
            .position(|v| *v == d)
    };
    fn minutes(s: &str) -> Option<u32> {
        let (h, m) = s.split_once(':')?;
        if h.len() != 2 || m.len() != 2 || !h.bytes().chain(m.bytes()).all(|n| n.is_ascii_digit()) {
            return None;
        }
        let (h, m) = (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?);
        (m < 60 && (h < 24 || (h == 24 && m == 0))).then_some(h * 60 + m)
    }
    let mut open = false;
    for rule in hours.split(';') {
        let rule = rule.trim();
        let mut days = [true; 7];
        let times = if day(rule.get(..2)?).is_some() {
            let (spec, times) = rule.split_once(' ')?;
            days.fill(false);
            for range in spec.split(',') {
                let (a, b) = range.split_once('-').unwrap_or((range, range));
                let (a, b) = (day(a)?, day(b)?);
                for i in 0..=(b + 7 - a) % 7 {
                    days[(a + i) % 7] = true
                }
            }
            times.trim()
        } else {
            rule
        };
        if matches!(times, "off" | "closed") {
            if days[today] {
                open = false
            }
            continue;
        }
        for part in times.split(',') {
            let (a, b) = part.trim().split_once('-')?;
            let (a, b) = (minutes(a)?, minutes(b)?);
            if a == b || a == 1440 {
                return None;
            }
            open |= if b > a {
                days[today] && (a..b).contains(&now)
            } else {
                days[today] && now >= a || days[(today + 6) % 7] && now < b
            };
        }
    }
    Some(open)
}
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OsmId(String);
impl FromStr for OsmId {
    type Err = ();
    fn from_str(raw: &str) -> Result<Self, ()> {
        let s = raw.strip_prefix("osm:").unwrap_or(raw);
        let (kind, id) = match s.get(..1) {
            Some("N") => ("node", &s[1..]),
            Some("W") => ("way", &s[1..]),
            Some("R") => ("relation", &s[1..]),
            _ => s.split_once(':').ok_or(())?,
        };
        if !matches!(kind, "node" | "way" | "relation") || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(());
        }
        let id = id.parse::<std::num::NonZeroU64>().map_err(|_| ())?;
        Ok(Self(format!("osm:{kind}:{id}")))
    }
}
impl std::fmt::Display for OsmId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl OsmId {
    pub fn tags(&self) -> [Tag; 2] {
        [
            Tag::custom(
                "i",
                [
                    self.to_string(),
                    format!(
                        "https://www.openstreetmap.org/{}",
                        self.0[4..].replace(':', "/")
                    ),
                ],
            ),
            Tag::custom("k", ["osm"]),
        ]
    }
}
fn values<'a>(e: &'a Event, key: &'a str) -> impl Iterator<Item = &'a [String]> {
    e.tags
        .iter()
        .map(|t| t.as_slice())
        .filter(move |s| s.first().is_some_and(|v| v == key))
}
fn tag<'a>(e: &'a Event, key: &'a str) -> Option<&'a str> {
    Some(values(e, key).next()?.get(1)?.as_str())
}
fn osm(e: &Event) -> Option<OsmId> {
    values(e, "i").find_map(|s| s.get(1)?.parse().ok())
}
fn photos(e: &Event) -> Vec<Vec<String>> {
    values(e, "imeta").map(|s| s[1..].to_vec()).collect()
}
fn extra(osm: Option<&OsmId>, photos: &[Vec<String>], point: Option<Point>) -> Vec<Tag> {
    let mut tags = point.map(Point::geo_tags).unwrap_or_default();
    if let Some(id) = osm {
        tags.extend(id.tags())
    }
    tags.extend(photos.iter().map(|p| Tag::custom("imeta", p.clone())));
    tags
}
#[derive(Debug, Clone, PartialEq)]
pub struct PlaceRecord {
    pub identifier: String,
    pub name: String,
    pub point: Point,
    pub osm: Option<OsmId>,
    pub photos: Vec<Vec<String>>,
    pub fields: BTreeMap<String, String>,
}
const FIELDS: [&str; 15] = [
    "alt",
    "amenity",
    "phone",
    "website",
    "logo_url",
    "opening_hours",
    "timezone",
    "wheelchair",
    "cuisine",
    "lud16",
    "addr:street",
    "addr:city",
    "addr:state",
    "addr:postcode",
    "addr:country",
];
impl PlaceRecord {
    pub fn parse(e: &Event) -> Option<Self> {
        if e.kind != Kind::Custom(37515) {
            return None;
        }
        let v: Value = serde_json::from_str(&e.content).ok()?;
        let g = match v["type"].as_str()? {
            "FeatureCollection" => &v["features"][0]["geometry"],
            "Feature" => &v["geometry"],
            _ => &v,
        };
        if g["type"] != "Point" {
            return None;
        }
        let c = &g["coordinates"];
        Some(Self {
            identifier: tag(e, "d")?.into(),
            name: tag(e, "name")?.into(),
            point: Point::new(c[1].as_f64()?, c[0].as_f64()?)?,
            osm: osm(e),
            photos: photos(e),
            fields: FIELDS
                .into_iter()
                .filter_map(|k| Some((k.into(), tag(e, k)?.into())))
                .collect(),
        })
    }
    pub fn builder(&self) -> EventBuilder {
        let mut tags = vec![
            Tag::identifier(&self.identifier),
            Tag::custom("name", [&self.name]),
        ];
        tags.extend(
            self.fields
                .iter()
                .filter(|(k, _)| FIELDS.contains(&k.as_str()))
                .map(|(k, v)| Tag::custom(k.as_str(), [v])),
        );
        tags.extend(extra(self.osm.as_ref(), &self.photos, Some(self.point)));
        EventBuilder::new(Kind::Custom(37515),json!({"type":"FeatureCollection","features":[{"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[self.point.lon,self.point.lat]}}]}).to_string()).tags(tags)
    }
}

pub fn normalized_rating(e: &Event, aspect: &str) -> Option<f64> {
    let v = values(e, "rating")
        .find(|s| s.get(2).is_some_and(|a| a == aspect))?
        .get(1)?
        .parse::<f64>()
        .ok()?;
    (0.0..=1.).contains(&v).then_some(v)
}
#[derive(Debug, Clone, PartialEq)]
pub struct PlaceReview {
    pub coordinate: Option<String>,
    pub osm: Option<OsmId>,
    pub rating: f64,
    pub aspects: BTreeMap<String, f64>,
    pub text: String,
    pub photos: Vec<Vec<String>>,
}
fn valid_coord(s: &str) -> bool {
    let mut parts = s.splitn(3, ':');
    parts.next() == Some("37515")
        && parts
            .next()
            .is_some_and(|pk| nostr::prelude::PublicKey::from_hex(pk).is_ok())
        && parts.next().is_some()
}
impl PlaceReview {
    pub fn parse(e: &Event) -> Option<Self> {
        let d = tag(e, "d")?;
        let id = osm(e).or_else(|| d.parse().ok());
        let coordinate = tag(e, "a").unwrap_or_else(|| d.strip_prefix("a:").unwrap_or(d));
        let coordinate = valid_coord(coordinate).then(|| coordinate.to_string());
        if coordinate.is_none() && id.is_none() {
            return None;
        }
        let rating = match e.kind {
            Kind::Custom(31555) => normalized_rating(e, "thumb")?,
            Kind::Custom(38381) => {
                let stars = tag(e, "rating")?.parse::<u8>().ok()?;
                if !(1..=5).contains(&stars) {
                    return None;
                }
                f64::from(stars) / 5.
            }
            _ => return None,
        };
        let aspects = ["quality", "value", "atmosphere", "service"]
            .into_iter()
            .filter_map(|a| Some((a.to_string(), normalized_rating(e, a)?)))
            .collect();
        Some(Self {
            coordinate,
            osm: id,
            rating,
            aspects,
            text: e.content.clone(),
            photos: photos(e),
        })
    }
    pub fn builder(&self, point: Option<Point>) -> Option<EventBuilder> {
        if !(0.0..=1.).contains(&self.rating) {
            return None;
        }
        let mut tags = extra(self.osm.as_ref(), &self.photos, point);
        let d = if let Some(c) = &self.coordinate {
            if !valid_coord(c) {
                return None;
            }
            tags.push(Tag::custom("a", [c]));
            format!("a:{c}")
        } else {
            self.osm.as_ref()?.to_string()
        };
        tags.extend([
            Tag::identifier(d),
            Tag::custom("t", ["place-review"]),
            Tag::custom("rating", [self.rating.to_string(), "thumb".into()]),
        ]);
        for (k, v) in &self.aspects {
            if !(0.0..=1.).contains(v) || k == "thumb" {
                return None;
            }
            tags.push(Tag::custom("rating", [v.to_string(), k.clone()]))
        }
        Some(EventBuilder::new(Kind::Custom(31555), &self.text).tags(tags))
    }
    /// Supply all relay matches for a single merged place.
    pub fn latest<'a>(
        events: impl IntoIterator<Item = &'a Event>,
    ) -> BTreeMap<nostr::prelude::PublicKey, Self> {
        let mut best = BTreeMap::new();
        for e in events {
            if let Some(r) = Self::parse(e) {
                let key = (e.created_at, std::cmp::Reverse(e.id));
                let entry = best.entry(e.pubkey).or_insert((key, r.clone()));
                if entry.0 < key {
                    *entry = (key, r)
                }
            }
        }
        best.into_iter().map(|(k, (_, v))| (k, v)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::prelude::*;
    #[test]
    fn adjacent() {
        let b = Bounds {
            west: -0.001,
            east: 0.001,
            south: -0.001,
            north: 0.001,
        };
        let c = visible_geohash_cells(b, 15).unwrap();
        assert!(c.complete);
        assert_eq!(c.cells.len(), 4);
        let date = visible_geohash_cells(
            Bounds {
                west: 179.999,
                east: -179.999,
                ..b
            },
            15,
        )
        .unwrap();
        assert!(date.complete);
        assert_eq!(date.cells.len(), 4);
        let world = visible_geohash_cells(
            Bounds {
                west: -180.,
                east: 180.,
                south: -85.,
                north: 85.,
            },
            2,
        )
        .unwrap();
        assert!(!world.complete && world.cells.len() <= 9);
        assert!(Bounds::decode("").is_none());
        assert!(Bounds::decode("not-a-cell").is_none());
    }
    #[test]
    fn local_rules() {
        let at = |d, h| {
            Some(
                chrono::NaiveDate::from_ymd_opt(2026, 12, d)
                    .unwrap()
                    .and_hms_opt(h, 0, 0)
                    .unwrap(),
            )
        };
        assert_eq!(is_place_open("Mo-Fr 09:00-17:00", at(14, 9)), Some(true));
        assert_eq!(is_place_open("Mo-Fr 09:00-17:00", at(14, 17)), Some(false));
        assert_eq!(is_place_open("Fr-Mo 18:00-02:00", at(15, 1)), Some(true));
        assert_eq!(is_place_open("Fr-Mo 18:00-02:00", at(15, 2)), Some(false));
        assert_eq!(
            is_place_open("09:00-12:00,13:00-21:00; Mo off", at(14, 10)),
            Some(false)
        );
        assert_eq!(is_place_open("24/7", None), Some(true));
        assert_eq!(is_place_open("PH closed", at(15, 10)), None);
        assert_eq!(is_place_open("Mo 09:00-12:00", None), None);
    }
    #[test]
    fn places_and_reviews() {
        let keys = Keys::generate();
        let id = "N123".parse::<OsmId>().unwrap();
        assert_eq!(id, "node:123".parse().unwrap());
        assert_eq!(id.to_string(), "osm:node:123");
        assert!("way:-1".parse::<OsmId>().is_err());
        let p = PlaceRecord {
            identifier: "cafe".into(),
            name: "Coffee".into(),
            point: Point::new(51., -1.).unwrap(),
            osm: Some(id.clone()),
            photos: vec![vec!["url https://example.com/a".into()]],
            fields: BTreeMap::from([("cuisine".into(), "coffee".into())]),
        };
        let e = p.builder().finalize(&keys).unwrap();
        assert_eq!(values(&e, "g").count(), 8);
        assert_eq!(PlaceRecord::parse(&e), Some(p.clone()));
        let mut r = PlaceReview {
            coordinate: None,
            osm: p.osm,
            rating: 0.8,
            aspects: BTreeMap::from([("service".into(), 1.)]),
            text: "Excellent".into(),
            photos: p.photos,
        };
        let e = r.builder(Some(p.point)).unwrap().finalize(&keys).unwrap();
        assert_eq!(tag(&e, "d"), Some("osm:node:123"));
        assert_eq!(PlaceReview::parse(&e), Some(r.clone()));
        r.coordinate = Some(format!("37515:{}:cafe", keys.public_key().to_hex()));
        let claimed = r.builder(None).unwrap().finalize(&keys).unwrap();
        assert_eq!(tag(&claimed, "a"), r.coordinate.as_deref());
        assert_eq!(PlaceReview::parse(&claimed), Some(r));
        let older = EventBuilder::new(Kind::Custom(38381), "old")
            .custom_created_at(Timestamp::from_secs(1))
            .tags([
                Tag::identifier("osm:node:123"),
                Tag::custom("rating", ["3"]),
            ])
            .finalize(&keys)
            .unwrap();
        assert_eq!(PlaceReview::parse(&older).unwrap().rating, 0.6);
        let reviews = PlaceReview::latest([&e, &older]);
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[&keys.public_key()].rating, 0.8);
    }
}
