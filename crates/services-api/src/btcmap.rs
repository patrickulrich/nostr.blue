//! BTCMap v4. A cursor is only advanced after validating the entire response.
//! Keep the cursor and rows in a single storage transaction.
use chrono::{DateTime, Utc};
use nostrblue_platform::http;
use nostrblue_protocol::places::Point;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;

pub mod contributions;
const PUBLIC: &str = "https://api.btcmap.org/v4";
const SNAPSHOT: &str = "https://cdn.static.btcmap.org/api/v4/places.json";
const PINS: &str = "id,lat,lon,icon,comments,boosted_until,updated_at,osm_id,name,verified_at,osm:payment:lightning,osm:payment:lightning_contactless,osm:payment:onchain,osm:payment:cashu";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Merchant {
    pub id: u64,
    pub lat: f64,
    pub lon: f64,
    pub icon: Option<String>,
    pub comments: Option<u32>,
    pub boosted_until: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub deleted_at: Option<DateTime<Utc>>,
    #[serde(flatten)]
    pub metadata: Metadata,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Metadata {
    pub name: Option<String>,
    pub osm_id: Option<String>,
    #[serde(default, deserialize_with = "verified_date")]
    pub verified_at: Option<chrono::NaiveDate>,
    #[serde(rename = "osm:payment:lightning")]
    pub lightning: Option<String>,
    #[serde(rename = "osm:payment:lightning_contactless")]
    pub nfc: Option<String>,
    #[serde(rename = "osm:payment:onchain")]
    pub onchain: Option<String>,
    #[serde(rename = "osm:payment:cashu")]
    pub cashu: Option<String>,
}

// Search sends RFC 3339 timestamps. The sync endpoint projects the OSM date.
fn verified_date<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<chrono::NaiveDate>, D::Error> {
    Option::<String>::deserialize(d)?
        .map(|s| {
            s.parse()
                .or_else(|_| DateTime::parse_from_rfc3339(&s).map(|dt| dt.date_naive()))
                .map_err(serde::de::Error::custom)
        })
        .transpose()
}

impl std::ops::Deref for Merchant {
    type Target = Metadata;
    fn deref(&self) -> &Metadata {
        &self.metadata
    }
}
impl Merchant {
    pub fn payments(&self) -> impl Iterator<Item = &'static str> {
        [
            ("Lightning", &self.lightning),
            ("NFC", &self.nfc),
            ("On-chain", &self.onchain),
            ("Cashu", &self.cashu),
        ]
        .into_iter()
        .filter_map(|(label, value)| {
            matches!(value.as_deref(), Some("yes" | "only" | "true")).then_some(label)
        })
    }
}
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Details {
    #[serde(flatten)]
    pub merchant: Merchant,
    pub address: Option<String>,
    pub description: Option<String>,
    pub opening_hours: Option<String>,
    pub website: Option<String>,
    pub phone: Option<String>,
    pub image: Option<String>,
    pub email: Option<String>,
    pub localized_name: Option<BTreeMap<String, String>>,
    pub localized_opening_hours: Option<BTreeMap<String, String>>,
    #[serde(rename = "osm:timezone")]
    pub timezone: Option<String>,
    pub payment_provider: Option<String>,
    pub required_app_url: Option<String>,
    #[serde(rename = "osm:contact:nostr")]
    pub nostr: Option<String>,
    #[serde(rename = "osm:cuisine")]
    pub cuisine: Option<String>,
    #[serde(rename = "osm:wheelchair")]
    pub wheelchair: Option<String>,
}
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct RankedCommunity {
    pub alias: String,
    pub name: String,
    pub places_total: u64,
    pub places_verified_1y: u64,
    pub grade: u8,
}
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct LocalCommunity {
    pub alias: String,
    pub tags: BTreeMap<String, serde_json::Value>,
}
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Community {
    pub name: String,
    pub website_url: String,
    pub icon: Option<String>,
    #[serde(default)]
    pub upcoming_events: Vec<Meetup>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Meetup {
    pub id: u64,
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    pub website: String,
    pub status: String,
    pub starts_at: DateTime<Utc>,
    pub ends_at: Option<DateTime<Utc>>,
    pub place_osm_id: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
    pub deleted_at: Option<DateTime<Utc>>,
}

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct Catalog {
    pub merchants: BTreeMap<u64, Merchant>,
    pub cursor: Option<DateTime<Utc>>,
    // Retained for serde backwards compatibility with cached catalogs.
    #[serde(default)]
    pub enriched: bool,
}
impl Catalog {
    fn apply(&mut self, rows: Vec<Merchant>, replace: bool) -> Result<(), String> {
        let mut next = if replace { None } else { self.cursor };
        for row in &rows {
            if Point::new(row.lat, row.lon).is_none() || row.updated_at.is_none() {
                return Err("Invalid merchant update".into());
            }
            next = next.max(row.updated_at);
        }
        if replace {
            self.merchants.clear();
        }
        for row in rows {
            if row.deleted_at.is_some() {
                self.merchants.remove(&row.id);
            } else {
                self.merchants.insert(row.id, row);
            }
        }
        self.cursor = next;
        self.enriched |= replace;
        Ok(())
    }
    /// Merge hydrated detail metadata into the cached catalog without touching
    /// the incremental sync cursor.
    pub fn merge_details(&mut self, details: &Details) {
        if Point::new(details.merchant.lat, details.merchant.lon).is_none() {
            return;
        }
        self.merchants
            .entry(details.merchant.id)
            .and_modify(|existing| {
                let m = &details.merchant.metadata;
                if m.name.is_some() {
                    existing.metadata.name.clone_from(&m.name);
                }
                if m.osm_id.is_some() {
                    existing.metadata.osm_id.clone_from(&m.osm_id);
                }
                if m.verified_at.is_some() {
                    existing.metadata.verified_at = m.verified_at;
                }
                if m.lightning.is_some() {
                    existing.metadata.lightning.clone_from(&m.lightning);
                }
                if m.nfc.is_some() {
                    existing.metadata.nfc.clone_from(&m.nfc);
                }
                if m.onchain.is_some() {
                    existing.metadata.onchain.clone_from(&m.onchain);
                }
                if m.cashu.is_some() {
                    existing.metadata.cashu.clone_from(&m.cashu);
                }
            })
            .or_insert_with(|| details.merchant.clone());
    }
}
#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct Calendar {
    pub events: BTreeMap<u64, Meetup>,
    pub cursor: Option<DateTime<Utc>>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Client(String);
impl Client {
    pub fn new(raw: &str) -> Result<Self, String> {
        let base = raw.trim().trim_end_matches('/');
        if base.is_empty() {
            return Ok(Self(PUBLIC.into()));
        }
        let url = http::validate_outbound_url(base, true)?;
        if url.query().is_some() || url.fragment().is_some() {
            return Err("Enter a BTCMap server base URL".into());
        }
        Ok(Self(if base.ends_with("/v4") {
            base.into()
        } else {
            format!("{base}/v4")
        }))
    }
    pub fn base(&self) -> &str {
        &self.0
    }
    async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        params: &[(&str, &str)],
        limit: usize,
    ) -> Result<T, String> {
        let url = format!("{}/{path}", self.0);
        Ok(request(&url, params, limit).await?.0)
    }
    pub async fn snapshot(&self) -> Result<Catalog, String> {
        if self.0 != PUBLIC {
            return Err("No public snapshot for this server".into());
        }
        let (rows, cursor) = request::<Vec<Merchant>>(SNAPSHOT, &[], 32 << 20).await?;
        let mut merchants = BTreeMap::new();
        for row in rows {
            Point::new(row.lat, row.lon).ok_or("Invalid BTCMap coordinates")?;
            if row.deleted_at.is_none() {
                merchants.insert(row.id, row);
            }
        }
        Ok(Catalog {
            merchants,
            cursor,
            enriched: false,
        })
    }
    pub async fn sync(&self, data: &mut Catalog) -> Result<(), String> {
        // Last-Modified is the initial cursor. Never download all coordinates
        // or the entire uncached origin table again when the CDN supplied a
        // usable snapshot; viewport/detail lookups hydrate full metadata lazily.
        let since = data.cursor.map(|d| d.to_rfc3339());
        let fields = format!("{PINS},deleted_at");
        let mut params = vec![("fields", PINS)];
        if let Some(s) = since.as_deref() {
            params = vec![
                ("fields", &fields),
                ("updated_since", s),
                ("include_deleted", "true"),
            ];
        }
        let rows = self.get("places", &params, 64 << 20).await?;
        data.apply(rows, since.is_none())?;
        Ok(())
    }
    pub async fn viewport_search(
        &self,
        center: Point,
        radius_km: f64,
    ) -> Result<Vec<Details>, String> {
        let radius = radius_km.clamp(1.0, 250.0);
        self.get(
            "places/search",
            &[
                ("lat", &center.lat.to_string()),
                ("lon", &center.lon.to_string()),
                ("radius_km", &radius.to_string()),
            ],
            4 << 20,
        )
        .await
    }
    pub async fn search(&self, q: &str, p: Point) -> Result<Vec<Details>, String> {
        #[derive(Deserialize)]
        struct Results {
            results: Vec<Details>,
        }
        let data: Results = self
            .get(
                "search",
                &[
                    ("q", q),
                    ("lat", &p.lat.to_string()),
                    ("lon", &p.lon.to_string()),
                    ("type_filter", "place"),
                ],
                2 << 20,
            )
            .await?;
        Ok(data.results)
    }
    pub async fn images(&self, id: u64) -> Result<Vec<String>, String> {
        #[derive(Deserialize)]
        struct Image {
            id: u64,
        }
        let path = format!("places/{id}/images");
        let rows: Vec<Image> = self.get(&path, &[], 1 << 20).await?;
        Ok(rows
            .into_iter()
            .take(12)
            .map(|i| format!("{}/{path}/{}?w=400&h=300", self.base(), i.id))
            .collect())
    }
    pub async fn comments(&self, id: u64) -> Result<Vec<String>, String> {
        #[derive(Deserialize)]
        struct Comment {
            text: String,
        }
        let rows: Vec<Comment> = self
            .get(&format!("places/{id}/comments"), &[], 2 << 20)
            .await?;
        Ok(rows.into_iter().map(|c| c.text).collect())
    }
    pub async fn details(&self, id: u64, lang: &str) -> Result<Details, String> {
        self.lookup(&id.to_string(), lang).await
    }
    pub async fn by_osm(
        &self,
        osm: &nostrblue_protocol::places::OsmId,
        lang: &str,
    ) -> Result<Details, String> {
        self.lookup(&osm.to_string()[4..], lang).await
    }
    async fn lookup(&self, id: &str, lang: &str) -> Result<Details, String> {
        let fields = format!(
            "{PINS},opening_hours,localized_opening_hours,address,description,phone,website,image,email,osm:timezone,payment_provider,required_app_url,osm:contact:nostr,osm:cuisine,osm:wheelchair"
        );
        self.get(
            &format!("places/{id}"),
            &[("fields", &fields), ("lang", lang)],
            1 << 20,
        )
        .await
    }
    pub async fn top_communities(&self) -> Result<Vec<RankedCommunity>, String> {
        self.get("communities/top", &[], 2 << 20).await
    }
    pub async fn place_communities(&self, id: u64) -> Result<Vec<LocalCommunity>, String> {
        self.get(
            &format!("places/{id}/areas"),
            &[("type", "community")],
            2 << 20,
        )
        .await
    }
    pub async fn communities(&self, p: Point) -> Result<Vec<Community>, String> {
        self.get(
            "areas",
            &[
                ("lat", &p.lat.to_string()),
                ("lon", &p.lon.to_string()),
                ("type", "community"),
            ],
            2 << 20,
        )
        .await
    }
    pub async fn meetups(&self, data: &mut Calendar, now: i64) -> Result<(), String> {
        let since = data.cursor.unwrap_or(DateTime::UNIX_EPOCH).to_rfc3339();
        let rows: Vec<Meetup> = self
            .get(
                "events",
                &[
                    ("updated_since", &since),
                    ("include_deleted", "true"),
                    ("status", "all"),
                ],
                32 << 20,
            )
            .await?;
        if rows
            .iter()
            .any(|r| r.updated_at.is_none() || Point::new(r.lat, r.lon).is_none())
        {
            return Err("Invalid meetup update".into());
        }
        for r in rows {
            data.cursor = data.cursor.max(r.updated_at);
            if r.deleted_at.is_some() || r.status != "live" {
                data.events.remove(&r.id);
            } else {
                data.events.insert(r.id, r);
            }
        }
        data.events
            .retain(|_, r| r.ends_at.unwrap_or(r.starts_at).timestamp() >= now);
        Ok(())
    }
}
async fn request<T: DeserializeOwned>(
    url: &str,
    params: &[(&str, &str)],
    limit: usize,
) -> Result<(T, Option<DateTime<Utc>>), String> {
    let client = http::http_client().map_err(|_| "BTCMap client unavailable")?;
    let resp = http::send_with_timeout(client.get(url).query(params), "BTCMap")
        .await
        .map_err(|_| "BTCMap unavailable")?;
    if !resp.status().is_success() {
        return Err(format!("BTCMap returned {}", resp.status()));
    }
    let modified = resp
        .headers()
        .get("last-modified")
        .and_then(|s| s.to_str().ok())
        .and_then(|s| {
            DateTime::parse_from_rfc2822(s)
                .or_else(|_| DateTime::parse_from_rfc3339(s))
                .ok()
        })
        .map(|d| d.to_utc());
    let value = http::read_response_json_bounded(resp, limit)
        .await
        .map_err(|_| "Invalid BTCMap response")?;
    Ok((value, modified))
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn sparse_cdn_pin_and_payment_projection() {
        let pin: Merchant =
            serde_json::from_value(json!({"id":7,"lat":1.2,"lon":-22.,"icon":"hotel"})).unwrap();
        assert!(pin.name.is_none());
        let info: Details = serde_json::from_value(json!({
            "id": 7,
            "lat": 1.2,
            "lon": -22.,
            "name": "Cafe",
            "osm_id": "node:29",
            "osm:payment:lightning_contactless": "yes",
            "osm:payment:onchain": "yes",
            "osm:contact:nostr": "merchant",
            "verified_at": "2026-01-02"
        }))
        .unwrap();
        let mut catalog = Catalog::default();
        catalog.merchants.insert(pin.id, pin);
        catalog.merge_details(&info);
        let merged = &catalog.merchants[&7];
        assert_eq!(merged.name.as_deref(), Some("Cafe"));
        assert_eq!(merged.osm_id.as_deref(), Some("node:29"));
        assert_eq!(info.nostr.as_deref(), Some("merchant"));
        assert_eq!(
            merged.payments().collect::<Vec<_>>(),
            vec!["NFC", "On-chain"]
        );
    }
    #[test]
    fn search_timestamp_matches_sync_date() {
        let row: Merchant = serde_json::from_value(
            json!({"id":42,"lat":1,"lon":2,"verified_at":"2026-01-02T00:00:00Z"}),
        )
        .unwrap();
        assert_eq!(row.verified_at, chrono::NaiveDate::from_ymd_opt(2026, 1, 2));
    }
    #[test]
    fn tombstones_and_invalid_batches() {
        let mut db = Catalog::default();
        let mut row:Merchant=serde_json::from_value(json!({"id":42,"lat":1,"lon":2,"osm:payment:lightning":"yes","verified_at":"2026-01-01","updated_at":"2026-01-01T00:00:00Z"})).unwrap();
        db.apply(vec![row.clone()], true).unwrap();
        let cursor = db.cursor;
        assert_eq!(
            db.merchants[&42].payments().collect::<Vec<_>>(),
            vec!["Lightning"]
        );
        row.deleted_at = row.updated_at;
        row.updated_at = Some(cursor.unwrap() + chrono::Duration::hours(1));
        let mut bad = row.clone();
        bad.updated_at = None;
        assert!(db.apply(vec![row.clone(), bad], false).is_err());
        assert_eq!(db.cursor, cursor);
        assert_eq!(db.merchants.len(), 1);
        db.apply(vec![row], false).unwrap();
        assert!(db.merchants.is_empty());
        assert!(db.cursor > cursor);
    }
}
