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
        let s = raw.trim();
        let s = s.strip_prefix("osm:").unwrap_or(s);
        let (kind, id) = match s.get(..1) {
            Some("N") => ("node", &s[1..]),
            Some("W") => ("way", &s[1..]),
            Some("R") => ("relation", &s[1..]),
            _ => s.split_once(':').or_else(|| s.split_once('/')).ok_or(())?,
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
    values(e, "i")
        .find_map(|s| s.get(1)?.parse().ok())
        .or_else(|| {
            values(e, "r")
                .find(|s| s.get(2).map(String::as_str) == Some("osm_ref"))
                .and_then(|s| s.get(1)?.parse().ok())
        })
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

// ── Trip Planning, Corridor Routing, GPX/GeoJSON Export & Private Trip Companions ──

/// Prefix for NIP-44 self-encrypted Trip Packing & Budget Scratchpads (`kind 30078`).
/// The suffix is the first 16 hex chars of `SHA256(board_a_tag)` so relays cannot
/// correlate a private scratchpad with the public Trip Board it accompanies.
const TRIP_SCRATCHPAD_D_PREFIX: &str = "nostr.blue/trip-notes/";

/// `d` tag for the user's NIP-44 self-encrypted Travel Scratch Map Passport (`kind 30078`).
pub const TRAVEL_PASSPORT_D_TAG: &str = "nostr.blue/travel-passport";

pub const TRIP_COMPANION_SCHEMA_VERSION: u32 = 1;

/// Great-circle distance in kilometers between two [`Point`] coordinates.
pub fn haversine_km(a: Point, b: Point) -> f64 {
    const EARTH_RADIUS_KM: f64 = 6371.0088;
    let d_lat = (b.lat - a.lat).to_radians();
    let d_lon = (b.lon - a.lon).to_radians();
    let lat1 = a.lat.to_radians();
    let lat2 = b.lat.to_radians();
    let h = (d_lat / 2.0).sin().powi(2) + lat1.cos() * lat2.cos() * (d_lon / 2.0).sin().powi(2);
    2.0 * EARTH_RADIUS_KM * h.sqrt().min(1.0).asin()
}

/// Shortest approximate distance in kilometers from `p` to route segment `a -> b`.
/// Powers "Along the Route" corridor discovery for Trip Boards.
pub fn point_to_segment_distance_km(p: Point, a: Point, b: Point) -> f64 {
    let mean_lat_rad = ((a.lat + b.lat) * 0.5).to_radians();
    let cos_lat = mean_lat_rad.cos().max(0.01);
    let ax = a.lon * cos_lat;
    let ay = a.lat;
    let bx = b.lon * cos_lat;
    let by = b.lat;
    let px = p.lon * cos_lat;
    let py = p.lat;
    let dx = bx - ax;
    let dy = by - ay;
    let len_sq = dx * dx + dy * dy;
    let t = if len_sq <= f64::EPSILON {
        0.0
    } else {
        (((px - ax) * dx + (py - ay) * dy) / len_sq).clamp(0.0, 1.0)
    };
    let proj = Point {
        lat: a.lat + t * (b.lat - a.lat),
        lon: a.lon + t * (b.lon - a.lon),
    };
    haversine_km(p, proj)
}

/// Cumulative sequential route distance in kilometers across ordered stops.
pub fn total_route_distance_km(stops: &[Point]) -> f64 {
    stops.windows(2).map(|w| haversine_km(w[0], w[1])).sum()
}

/// Evaluate whether a place is open at `now_secs + offset_hours` (powers the "Open At..." time slider).
#[cfg(test)]
pub fn is_place_open_at_offset(rule: &str, now_secs: u64, offset_hours: i64) -> Option<bool> {
    let target_secs = (now_secs as i64).saturating_add(offset_hours.saturating_mul(3600));
    let dt = chrono::DateTime::from_timestamp(target_secs, 0)?.naive_utc();
    is_place_open(rule, Some(dt))
}

/// Compute the legacy unsalted hashed `d` tag for a Trip Board's encrypted scratchpad
/// (retained for read-migration of pre-keyed scratchpads).
pub fn trip_scratchpad_d_tag(board_a_tag: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(board_a_tag.trim().as_bytes());
    let digest = hasher.finalize();
    let hex_prefix = hex::encode(&digest[..8]);
    format!("{TRIP_SCRATCHPAD_D_PREFIX}{hex_prefix}")
}

/// Compute a secret-keyed, unlinkable `d` tag for a Trip Board's encrypted scratchpad
/// so relay observers cannot correlate `kind 30078` scratchpads with public Trip Boards.
pub fn trip_scratchpad_d_tag_keyed(board_a_tag: &str, secret_salt: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"nostr.blue/trip-pad-v2\0");
    hasher.update(secret_salt);
    hasher.update(b"\0");
    hasher.update(board_a_tag.trim().as_bytes());
    let digest = hasher.finalize();
    let hex_prefix = hex::encode(&digest[..16]);
    format!("{TRIP_SCRATCHPAD_D_PREFIX}v2:{hex_prefix}")
}

/// Optional Sovereign Business Self-Claiming storefront coordinate (`["a", "30405:...", relay, "storefront"]`).
pub fn extract_storefront_coordinate(event: &Event) -> Option<String> {
    event.tags.iter().find_map(|tag| {
        let s = tag.as_slice();
        if s.first().map(String::as_str) == Some("a")
            && s.get(3).map(String::as_str) == Some("storefront")
        {
            s.get(1).cloned()
        } else {
            None
        }
    })
}

/// Optional Sovereign Business payment method tags (`["payment", "lightning" | "onchain" | "nfc" | "cashu"]`).
pub fn extract_payment_methods(event: &Event) -> Vec<String> {
    event
        .tags
        .iter()
        .filter_map(|tag| {
            let s = tag.as_slice();
            if s.first().map(String::as_str) == Some("payment") {
                s.get(1).map(|v| v.trim().to_ascii_lowercase())
            } else {
                None
            }
        })
        .filter(|v| !v.is_empty())
        .collect()
}

/// Serializable stop entry for GPX / GeoJSON / Post-Trip Memory Reel exports.
#[derive(Clone, Debug, PartialEq)]
pub struct TripStopExport {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    pub note: Option<String>,
    pub section: Option<String>,
}

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        // Strip XML 1.0 illegal control characters.
        if (ch as u32) < 0x20 && !matches!(ch, '\t' | '\n' | '\r') {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn is_valid_export_coord(lat: f64, lon: f64) -> bool {
    lat.is_finite()
        && lon.is_finite()
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
}

fn sanitize_md_inline(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\r' | '\n' => out.push(' '),
            '\\' | '*' | '_' | '`' | '[' | ']' | '<' | '>' => {
                out.push('\\');
                out.push(ch);
            }
            c if (c as u32) < 0x20 && c != '\t' => {}
            _ => out.push(ch),
        }
    }
    out
}

/// Export ordered Trip Board stops to valid GPX 1.1 XML (waypoints + sequential route).
pub fn export_trip_gpx(board_title: &str, stops: &[TripStopExport]) -> String {
    let valid_stops: Vec<&TripStopExport> = stops
        .iter()
        .filter(|s| is_valid_export_coord(s.lat, s.lon))
        .collect();
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <gpx version=\"1.1\" creator=\"nostr.blue\" xmlns=\"http://www.topografix.com/GPX/1/1\">\n",
    );
    out.push_str(&format!(
        "  <metadata><name>{}</name></metadata>\n",
        xml_escape(board_title)
    ));
    for stop in &valid_stops {
        out.push_str(&format!(
            "  <wpt lat=\"{:.6}\" lon=\"{:.6}\">\n    <name>{}</name>\n",
            stop.lat,
            stop.lon,
            xml_escape(&stop.name)
        ));
        if let Some(ref note) = stop.note
            && !note.trim().is_empty()
        {
            out.push_str(&format!("    <desc>{}</desc>\n", xml_escape(note.trim())));
        }
        if let Some(ref sec) = stop.section
            && !sec.trim().is_empty()
        {
            out.push_str(&format!("    <type>{}</type>\n", xml_escape(sec.trim())));
        }
        out.push_str("  </wpt>\n");
    }
    if valid_stops.len() >= 2 {
        out.push_str(&format!(
            "  <rte>\n    <name>{}</name>\n",
            xml_escape(board_title)
        ));
        for stop in &valid_stops {
            out.push_str(&format!(
                "    <rtept lat=\"{:.6}\" lon=\"{:.6}\"><name>{}</name></rtept>\n",
                stop.lat,
                stop.lon,
                xml_escape(&stop.name)
            ));
        }
        out.push_str("  </rte>\n");
    }
    out.push_str("</gpx>\n");
    out
}

/// Export ordered Trip Board stops to a GeoJSON FeatureCollection (`Point` stops + `LineString` route).
pub fn export_trip_geojson(board_title: &str, stops: &[TripStopExport]) -> String {
    let valid_stops: Vec<&TripStopExport> = stops
        .iter()
        .filter(|s| is_valid_export_coord(s.lat, s.lon))
        .collect();
    let mut features: Vec<Value> = valid_stops
        .iter()
        .enumerate()
        .map(|(i, s)| {
            json!({
                "type": "Feature",
                "geometry": {
                    "type": "Point",
                    "coordinates": [s.lon, s.lat]
                },
                "properties": {
                    "order": i + 1,
                    "name": s.name,
                    "note": s.note,
                    "section": s.section
                }
            })
        })
        .collect();
    if valid_stops.len() >= 2 {
        let coords: Vec<Value> = valid_stops.iter().map(|s| json!([s.lon, s.lat])).collect();
        features.push(json!({
            "type": "Feature",
            "geometry": {
                "type": "LineString",
                "coordinates": coords
            },
            "properties": {
                "name": board_title,
                "kind": "route"
            }
        }));
    }
    serde_json::to_string_pretty(&json!({
        "type": "FeatureCollection",
        "name": board_title,
        "features": features
    }))
    .unwrap_or_else(|_| "{}".to_string())
}

/// Export ordered Trip Board stops to a clean Markdown Post-Trip Memory Reel.
pub fn export_trip_markdown_reel(board_title: &str, stops: &[TripStopExport]) -> String {
    let mut out = format!("# {}\n\n", sanitize_md_inline(board_title));
    let points: Vec<Point> = stops
        .iter()
        .filter_map(|s| Point::new(s.lat, s.lon))
        .collect();
    let total_km = total_route_distance_km(&points);
    if !stops.is_empty() {
        out.push_str(&format!(
            "*{} stops · {:.1} km route*\n\n",
            stops.len(),
            total_km
        ));
    }
    for (idx, stop) in stops.iter().enumerate() {
        let sec = stop
            .section
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| format!(" ({})", sanitize_md_inline(s)))
            .unwrap_or_default();
        out.push_str(&format!(
            "{}. **{}**{}\n",
            idx + 1,
            sanitize_md_inline(&stop.name),
            sec
        ));
        if let Some(ref note) = stop.note
            && !note.trim().is_empty()
        {
            for line in note.trim().lines() {
                out.push_str(&format!("   > {}\n", sanitize_md_inline(line)));
            }
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TripPackingItem {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub packed: bool,
}

/// Encrypted Private Trip Packing, Visited Checkoffs & Budget Scratchpad (`kind 30078`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TripScratchpad {
    #[serde(default = "default_trip_schema_version")]
    pub schema_version: u32,
    pub board: String,
    #[serde(default)]
    pub packing: Vec<TripPackingItem>,
    #[serde(default)]
    pub visited_pins: Vec<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

fn default_trip_schema_version() -> u32 {
    TRIP_COMPANION_SCHEMA_VERSION
}

impl TripScratchpad {
    pub fn new(board_a_tag: String, now_secs: u64) -> Self {
        Self {
            schema_version: TRIP_COMPANION_SCHEMA_VERSION,
            board: board_a_tag,
            packing: Vec::new(),
            visited_pins: Vec::new(),
            notes: String::new(),
            updated_at: now_secs,
            extra: BTreeMap::new(),
        }
    }

    pub fn is_read_only_future_schema(&self) -> bool {
        self.schema_version > TRIP_COMPANION_SCHEMA_VERSION
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PassportVisit {
    pub target: String,
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    #[serde(default)]
    pub city: Option<String>,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub paid_bitcoin: bool,
    pub visited_at: u64,
}

/// Encrypted Private Travel Scratch Map Passport (`kind 30078`, `d="nostr.blue/travel-passport"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TravelPassport {
    #[serde(default = "default_trip_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub visits: Vec<PassportVisit>,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for TravelPassport {
    fn default() -> Self {
        Self {
            schema_version: TRIP_COMPANION_SCHEMA_VERSION,
            visits: Vec::new(),
            updated_at: 0,
            extra: BTreeMap::new(),
        }
    }
}

impl TravelPassport {
    pub fn is_read_only_future_schema(&self) -> bool {
        self.schema_version > TRIP_COMPANION_SCHEMA_VERSION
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
    #[test]
    fn legacy_osm_ref_and_empty_tags_are_safe() {
        let keys = Keys::generate();
        let ev = EventBuilder::new(
            Kind::Custom(37515),
            r#"{"type":"Point","coordinates":[-74.0,40.7]}"#,
        )
        .tags([
            Tag::identifier("legacy-cafe"),
            Tag::custom("name", ["Legacy Cafe"]),
            Tag::custom("r", ["osm:way:456", "osm_ref"]),
        ])
        .finalize(&keys)
        .unwrap();
        let parsed = PlaceRecord::parse(&ev).expect("legacy osm_ref place");
        assert_eq!(parsed.osm, Some("way:456".parse().unwrap()));
    }

    #[test]
    fn trip_geometry_corridor_and_exports() {
        let a = Point::new(40.7128, -74.0060).unwrap();
        let b = Point::new(40.7580, -73.9855).unwrap();
        let dist = haversine_km(a, b);
        assert!((dist - 5.3).abs() < 0.5, "expected ~5.3 km, got {dist}");

        // Midpoint should lie ~0 km from segment AB
        let mid = Point::new((a.lat + b.lat) / 2.0, (a.lon + b.lon) / 2.0).unwrap();
        assert!(point_to_segment_distance_km(mid, a, b) < 0.05);

        let total = total_route_distance_km(&[a, mid, b]);
        assert!((total - dist).abs() < 0.1);

        let stops = vec![
            TripStopExport {
                name: "Coffee & Co".into(),
                lat: a.lat,
                lon: a.lon,
                note: Some("Morning espresso <best>".into()),
                section: Some("Day 1".into()),
            },
            TripStopExport {
                name: "Midtown Spot".into(),
                lat: b.lat,
                lon: b.lon,
                note: None,
                section: Some("Day 1".into()),
            },
        ];
        let gpx = export_trip_gpx("NYC Trip & Food", &stops);
        assert!(gpx.contains("<gpx version=\"1.1\""));
        assert!(gpx.contains("NYC Trip &amp; Food"));
        assert!(gpx.contains("Coffee &amp; Co"));
        assert!(gpx.contains("<rtept"));

        let geojson = export_trip_geojson("NYC Trip", &stops);
        assert!(geojson.contains("\"FeatureCollection\""));
        assert!(geojson.contains("\"LineString\""));

        let md = export_trip_markdown_reel("NYC Trip", &stops);
        assert!(md.contains("# NYC Trip"));
        assert!(md.contains("1. **Coffee & Co** (Day 1)"));
        assert!(md.contains(r"Morning espresso \<best\>"));
        assert!(!md.contains("<best>"));
    }

    #[test]
    fn trip_scratchpad_privacy_hash_and_future_schema() {
        let board_a = "30067:aaaa:tokyo-trip";
        let d_tag = trip_scratchpad_d_tag(board_a);
        assert!(d_tag.starts_with(TRIP_SCRATCHPAD_D_PREFIX));
        assert!(!d_tag.contains("tokyo-trip"));
        assert_eq!(d_tag, trip_scratchpad_d_tag(board_a));

        let mut pad = TripScratchpad::new(board_a.into(), 123);
        assert!(!pad.is_read_only_future_schema());
        pad.schema_version = TRIP_COMPANION_SCHEMA_VERSION + 1;
        assert!(pad.is_read_only_future_schema());

        let at_ts = chrono::NaiveDate::from_ymd_opt(2026, 12, 14)
            .unwrap()
            .and_hms_opt(8, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp() as u64;
        assert_eq!(
            is_place_open_at_offset("Mo-Fr 09:00-17:00", at_ts, 0),
            Some(false)
        );
        assert_eq!(
            is_place_open_at_offset("Mo-Fr 09:00-17:00", at_ts, 2),
            Some(true)
        );
    }

    #[test]
    fn osm_id_accepts_colon_slash_and_shorthand_formats() {
        assert_eq!(
            "node/12345".parse::<OsmId>().unwrap().to_string(),
            "osm:node:12345"
        );
        assert_eq!(
            "way/67890".parse::<OsmId>().unwrap().to_string(),
            "osm:way:67890"
        );
        assert_eq!(
            "relation/111".parse::<OsmId>().unwrap().to_string(),
            "osm:relation:111"
        );
        assert_eq!(
            "osm:node/12345".parse::<OsmId>().unwrap().to_string(),
            "osm:node:12345"
        );
        assert_eq!(
            "  way:67890  ".parse::<OsmId>().unwrap().to_string(),
            "osm:way:67890"
        );
        assert_eq!(
            "N12345".parse::<OsmId>().unwrap().to_string(),
            "osm:node:12345"
        );
        assert!("node/0".parse::<OsmId>().is_err());
        assert!("node/123/extra".parse::<OsmId>().is_err());
        assert!("unknown/123".parse::<OsmId>().is_err());
    }
}
