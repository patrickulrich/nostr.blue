//! BTCMap v4. A cursor is only advanced after validating the entire response.
//! Keep the cursor and rows in a single storage transaction.
use chrono::{DateTime, Utc};
use nostrblue_platform::http;
use nostrblue_protocol::places::Point;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;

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

#[derive(Deserialize)]
struct Enrichment {
    id: u64,
    #[serde(flatten)]
    metadata: Metadata,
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
    pub payment_provider: Option<String>,
    pub required_app_url: Option<String>,
    #[serde(rename = "osm:contact:nostr")]
    pub nostr: Option<String>,
    #[serde(rename = "osm:cuisine")]
    pub cuisine: Option<String>,
    #[serde(rename = "osm:wheelchair")]
    pub wheelchair: Option<String>,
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
    // The CDN snapshot is deliberately sparse. Project payment fields once.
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
        // again when the CDN supplied a usable timestamp.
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
        if !data.enriched {
            // A separate one-time projection fills the snapshot's missing
            // columns. It must never advance the coordinate/deletion cursor.
            let fields = "id,osm_id,name,verified_at,osm:payment:lightning,osm:payment:lightning_contactless,osm:payment:onchain,osm:payment:cashu";
            if let Ok(extra) = self
                .get::<Vec<Enrichment>>("places", &[("fields", fields)], 32 << 20)
                .await
            {
                for item in extra {
                    if let Some(row) = data.merchants.get_mut(&item.id) {
                        row.metadata = item.metadata
                    }
                }
                data.enriched = true;
            }
        }
        Ok(())
    }
    pub async fn details(&self, id: u64, lang: &str) -> Result<Details, String> {
        let fields = format!(
            "{PINS},opening_hours,address,description,phone,website,payment_provider,required_app_url,osm:contact:nostr,osm:cuisine,osm:wheelchair"
        );
        self.get(
            &format!("places/{id}"),
            &[("fields", &fields), ("lang", lang)],
            1 << 20,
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
        let mut pin: Merchant =
            serde_json::from_value(json!({"id":7,"lat":1.2,"lon":-22.,"icon":"hotel"})).unwrap();
        assert!(pin.name.is_none());
        let extra:Enrichment=serde_json::from_value(json!({"id":7,"osm_id":"node:29","osm:payment:lightning_contactless":"yes","verified_at":"2026-01-02"})).unwrap();
        pin.metadata = extra.metadata;
        assert_eq!(pin.payments().collect::<Vec<_>>(), vec!["NFC"]);
        let info:Details=serde_json::from_value(json!({"id":7,"lat":1.2,"lon":-22.,"name":"Cafe","osm:payment:onchain":"yes","osm:contact:nostr":"merchant"})).unwrap();
        assert_eq!(info.merchant.name.as_deref(), Some("Cafe"));
        assert_eq!(info.nostr.as_deref(), Some("merchant"));
        assert_eq!(
            info.merchant.payments().collect::<Vec<_>>(),
            vec!["On-chain"]
        );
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
