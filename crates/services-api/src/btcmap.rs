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
/// Maximum number of untagged search rows hydrated per viewport/text search via `/v4/places/{id}`.
const MAX_VIEWPORT_HYDRATE: usize = 16;
/// Number of concurrent `/v4/places/{id}` hydration requests per batch.
const VIEWPORT_HYDRATE_CONCURRENCY: usize = 4;

fn lookup_fields() -> String {
    format!(
        "{PINS},opening_hours,osm:opening_hours,osm_json,address,description,phone,website,image,email,osm:timezone,payment_provider,required_app_url,osm:contact:nostr,osm:cuisine,osm:wheelchair"
    )
}

fn non_empty_string(opt: Option<String>) -> Option<String> {
    opt.and_then(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

/// Extract an OSM tag value from BTCMap v4's `osm_json` payload, supporting both
/// a flat tag object (`{"opening_hours": "...", "payment:lightning": "yes"}`) and
/// an Overpass-style element wrapper (`{"type": "node", "id": 1, "tags": {...}}`).
fn osm_tag(osm_json: Option<&serde_json::Value>, keys: &[&str]) -> Option<String> {
    let obj = osm_json.and_then(|v| {
        v.get("tags")
            .and_then(|t| t.as_object())
            .or_else(|| v.as_object())
    })?;
    for key in keys {
        match obj.get(*key) {
            Some(serde_json::Value::String(s)) => {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
            Some(serde_json::Value::Bool(b)) => {
                return Some(if *b { "yes" } else { "no" }.to_string());
            }
            _ => {}
        }
    }
    None
}

fn osm_id_from_json(osm_json: Option<&serde_json::Value>) -> Option<String> {
    let obj = osm_json?.as_object()?;
    let kind = obj.get("type")?.as_str()?;
    if !matches!(kind, "node" | "way" | "relation") {
        return None;
    }
    let id = obj.get("id")?.as_u64()?;
    (id > 0).then(|| format!("{kind}:{id}"))
}

#[derive(Clone, Debug, PartialEq, Serialize)]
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

#[derive(Deserialize)]
struct RawMerchant {
    id: u64,
    lat: f64,
    lon: f64,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    comments: Option<u32>,
    #[serde(default)]
    boosted_until: Option<DateTime<Utc>>,
    #[serde(default)]
    updated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    deleted_at: Option<DateTime<Utc>>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    osm_id: Option<String>,
    #[serde(default, deserialize_with = "verified_date")]
    verified_at: Option<chrono::NaiveDate>,
    #[serde(default, rename = "osm:payment:lightning")]
    lightning: Option<String>,
    #[serde(default, rename = "osm:payment:lightning_contactless")]
    nfc: Option<String>,
    #[serde(default, rename = "osm:payment:onchain")]
    onchain: Option<String>,
    #[serde(default, rename = "osm:payment:cashu")]
    cashu: Option<String>,
    #[serde(default)]
    osm_json: Option<serde_json::Value>,
}

impl From<RawMerchant> for Merchant {
    fn from(raw: RawMerchant) -> Self {
        let osm = raw.osm_json.as_ref();
        Self {
            id: raw.id,
            lat: raw.lat,
            lon: raw.lon,
            icon: raw.icon,
            comments: raw.comments,
            boosted_until: raw.boosted_until,
            updated_at: raw.updated_at,
            deleted_at: raw.deleted_at,
            metadata: Metadata {
                name: non_empty_string(raw.name).or_else(|| osm_tag(osm, &["name"])),
                osm_id: non_empty_string(raw.osm_id).or_else(|| osm_id_from_json(osm)),
                verified_at: raw.verified_at,
                lightning: non_empty_string(raw.lightning)
                    .or_else(|| osm_tag(osm, &["payment:lightning"])),
                nfc: non_empty_string(raw.nfc)
                    .or_else(|| osm_tag(osm, &["payment:lightning_contactless"])),
                onchain: non_empty_string(raw.onchain)
                    .or_else(|| osm_tag(osm, &["payment:onchain", "payment:bitcoin"])),
                cashu: non_empty_string(raw.cashu).or_else(|| osm_tag(osm, &["payment:cashu"])),
            },
        }
    }
}

impl<'de> Deserialize<'de> for Merchant {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        RawMerchant::deserialize(deserializer).map(Self::from)
    }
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
    pub fn has_payment_tags(&self) -> bool {
        self.lightning.is_some()
            || self.nfc.is_some()
            || self.onchain.is_some()
            || self.cashu.is_some()
    }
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
#[derive(Debug, Clone, PartialEq)]
pub struct Details {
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
    pub timezone: Option<String>,
    pub payment_provider: Option<String>,
    pub required_app_url: Option<String>,
    pub nostr: Option<String>,
    pub cuisine: Option<String>,
    pub wheelchair: Option<String>,
}

#[derive(Deserialize)]
struct RawDetails {
    id: u64,
    lat: f64,
    lon: f64,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    comments: Option<u32>,
    #[serde(default)]
    boosted_until: Option<DateTime<Utc>>,
    #[serde(default)]
    updated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    deleted_at: Option<DateTime<Utc>>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    osm_id: Option<String>,
    #[serde(default, deserialize_with = "verified_date")]
    verified_at: Option<chrono::NaiveDate>,
    #[serde(default, rename = "osm:payment:lightning")]
    lightning: Option<String>,
    #[serde(default, rename = "osm:payment:lightning_contactless")]
    nfc: Option<String>,
    #[serde(default, rename = "osm:payment:onchain")]
    onchain: Option<String>,
    #[serde(default, rename = "osm:payment:cashu")]
    cashu: Option<String>,
    #[serde(default)]
    address: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    opening_hours: Option<String>,
    #[serde(default, rename = "osm:opening_hours")]
    osm_opening_hours: Option<String>,
    #[serde(default)]
    website: Option<String>,
    #[serde(default)]
    phone: Option<String>,
    #[serde(default)]
    image: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    localized_name: Option<BTreeMap<String, String>>,
    #[serde(default)]
    localized_opening_hours: Option<BTreeMap<String, String>>,
    #[serde(default, rename = "osm:timezone")]
    timezone: Option<String>,
    #[serde(default)]
    payment_provider: Option<String>,
    #[serde(default)]
    required_app_url: Option<String>,
    #[serde(default, rename = "osm:contact:nostr")]
    nostr: Option<String>,
    #[serde(default, rename = "osm:cuisine")]
    cuisine: Option<String>,
    #[serde(default, rename = "osm:wheelchair")]
    wheelchair: Option<String>,
    #[serde(default)]
    osm_json: Option<serde_json::Value>,
}

impl From<RawDetails> for Details {
    fn from(raw: RawDetails) -> Self {
        let osm = raw.osm_json.as_ref();
        let merchant = Merchant {
            id: raw.id,
            lat: raw.lat,
            lon: raw.lon,
            icon: raw.icon,
            comments: raw.comments,
            boosted_until: raw.boosted_until,
            updated_at: raw.updated_at,
            deleted_at: raw.deleted_at,
            metadata: Metadata {
                name: non_empty_string(raw.name).or_else(|| osm_tag(osm, &["name"])),
                osm_id: non_empty_string(raw.osm_id).or_else(|| osm_id_from_json(osm)),
                verified_at: raw.verified_at,
                lightning: non_empty_string(raw.lightning)
                    .or_else(|| osm_tag(osm, &["payment:lightning"])),
                nfc: non_empty_string(raw.nfc)
                    .or_else(|| osm_tag(osm, &["payment:lightning_contactless"])),
                onchain: non_empty_string(raw.onchain)
                    .or_else(|| osm_tag(osm, &["payment:onchain", "payment:bitcoin"])),
                cashu: non_empty_string(raw.cashu).or_else(|| osm_tag(osm, &["payment:cashu"])),
            },
        };
        Self {
            merchant,
            address: non_empty_string(raw.address),
            description: non_empty_string(raw.description)
                .or_else(|| osm_tag(osm, &["description"])),
            opening_hours: non_empty_string(raw.opening_hours)
                .or_else(|| non_empty_string(raw.osm_opening_hours))
                .or_else(|| osm_tag(osm, &["opening_hours"])),
            website: non_empty_string(raw.website)
                .or_else(|| osm_tag(osm, &["website", "contact:website"])),
            phone: non_empty_string(raw.phone)
                .or_else(|| osm_tag(osm, &["phone", "contact:phone"])),
            image: non_empty_string(raw.image),
            email: non_empty_string(raw.email)
                .or_else(|| osm_tag(osm, &["email", "contact:email"])),
            localized_name: raw.localized_name,
            localized_opening_hours: raw.localized_opening_hours,
            timezone: non_empty_string(raw.timezone).or_else(|| osm_tag(osm, &["timezone"])),
            payment_provider: non_empty_string(raw.payment_provider),
            required_app_url: non_empty_string(raw.required_app_url),
            nostr: non_empty_string(raw.nostr)
                .or_else(|| osm_tag(osm, &["contact:nostr", "nostr"])),
            cuisine: non_empty_string(raw.cuisine).or_else(|| osm_tag(osm, &["cuisine"])),
            wheelchair: non_empty_string(raw.wheelchair)
                .or_else(|| osm_tag(osm, &["wheelchair"])),
        }
    }
}

impl<'de> Deserialize<'de> for Details {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        RawDetails::deserialize(deserializer).map(Self::from)
    }
}

impl Details {
    /// Overlay non-empty fields from a hydrated `/v4/places/{id}` response onto `self`.
    pub fn merge_from(&mut self, other: &Details) {
        let dst = &mut self.merchant.metadata;
        let src = &other.merchant.metadata;
        if src.name.is_some() {
            dst.name.clone_from(&src.name);
        }
        if src.osm_id.is_some() {
            dst.osm_id.clone_from(&src.osm_id);
        }
        if src.verified_at.is_some() {
            dst.verified_at = src.verified_at;
        }
        if src.lightning.is_some() {
            dst.lightning.clone_from(&src.lightning);
        }
        if src.nfc.is_some() {
            dst.nfc.clone_from(&src.nfc);
        }
        if src.onchain.is_some() {
            dst.onchain.clone_from(&src.onchain);
        }
        if src.cashu.is_some() {
            dst.cashu.clone_from(&src.cashu);
        }
        if other.address.is_some() {
            self.address.clone_from(&other.address);
        }
        if other.description.is_some() {
            self.description.clone_from(&other.description);
        }
        if other.opening_hours.is_some() {
            self.opening_hours.clone_from(&other.opening_hours);
        }
        if other.website.is_some() {
            self.website.clone_from(&other.website);
        }
        if other.phone.is_some() {
            self.phone.clone_from(&other.phone);
        }
        if other.image.is_some() {
            self.image.clone_from(&other.image);
        }
        if other.email.is_some() {
            self.email.clone_from(&other.email);
        }
        if other.localized_name.is_some() {
            self.localized_name.clone_from(&other.localized_name);
        }
        if other.localized_opening_hours.is_some() {
            self.localized_opening_hours
                .clone_from(&other.localized_opening_hours);
        }
        if other.timezone.is_some() {
            self.timezone.clone_from(&other.timezone);
        }
        if other.payment_provider.is_some() {
            self.payment_provider.clone_from(&other.payment_provider);
        }
        if other.required_app_url.is_some() {
            self.required_app_url.clone_from(&other.required_app_url);
        }
        if other.nostr.is_some() {
            self.nostr.clone_from(&other.nostr);
        }
        if other.cuisine.is_some() {
            self.cuisine.clone_from(&other.cuisine);
        }
        if other.wheelchair.is_some() {
            self.wheelchair.clone_from(&other.wheelchair);
        }
    }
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
    async fn hydrate_missing_tags(&self, rows: &mut [Details], center: Point) {
        let mut hydrate_indices: Vec<(usize, f64)> = rows
            .iter()
            .enumerate()
            .filter(|(_, d)| !d.merchant.has_payment_tags())
            .map(|(idx, d)| {
                let dlat = d.merchant.lat - center.lat;
                let dlon = d.merchant.lon - center.lon;
                (idx, dlat * dlat + dlon * dlon)
            })
            .collect();
        if hydrate_indices.is_empty() {
            return;
        }
        hydrate_indices.sort_by(|a, b| a.1.total_cmp(&b.1));
        hydrate_indices.truncate(MAX_VIEWPORT_HYDRATE);
        for chunk in hydrate_indices.chunks(VIEWPORT_HYDRATE_CONCURRENCY) {
            let batch = chunk.iter().map(|&(idx, _)| {
                let id = rows[idx].merchant.id;
                async move { (idx, self.lookup(&id.to_string(), "en").await) }
            });
            for (idx, res) in futures::future::join_all(batch).await {
                if let Ok(full) = res {
                    rows[idx].merge_from(&full);
                }
            }
        }
    }
    pub async fn viewport_search(
        &self,
        center: Point,
        radius_km: f64,
    ) -> Result<Vec<Details>, String> {
        let radius = radius_km.clamp(1.0, 250.0);
        let mut rows: Vec<Details> = self
            .get(
                "places/search",
                &[
                    ("lat", &center.lat.to_string()),
                    ("lon", &center.lon.to_string()),
                    ("radius_km", &radius.to_string()),
                ],
                4 << 20,
            )
            .await?;
        self.hydrate_missing_tags(&mut rows, center).await;
        Ok(rows)
    }
    pub async fn search(&self, q: &str, p: Point) -> Result<Vec<Details>, String> {
        #[derive(Deserialize)]
        struct Results {
            results: Vec<Details>,
        }
        let mut data: Results = self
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
        self.hydrate_missing_tags(&mut data.results, p).await;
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
        let fields = lookup_fields();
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

    #[test]
    fn osm_json_extracts_payment_tags_and_opening_hours_flat_and_nested() {
        // Flat `osm_json` tag map without top-level `osm:*` projections or `localized_opening_hours`.
        let flat: Details = serde_json::from_value(json!({
            "id": 101,
            "lat": 47.37,
            "lon": 8.54,
            "osm_json": {
                "name": "Satoshi Roasters",
                "opening_hours": "Mo-Fr 07:30-18:00",
                "payment:lightning": "yes",
                "payment:cashu": "yes",
                "contact:nostr": "npub1example",
                "cuisine": "coffee_shop",
                "wheelchair": "yes",
                "timezone": "Europe/Zurich"
            }
        }))
        .unwrap();
        assert_eq!(flat.merchant.name.as_deref(), Some("Satoshi Roasters"));
        assert_eq!(flat.opening_hours.as_deref(), Some("Mo-Fr 07:30-18:00"));
        assert!(flat.localized_opening_hours.is_none());
        assert_eq!(flat.nostr.as_deref(), Some("npub1example"));
        assert_eq!(flat.cuisine.as_deref(), Some("coffee_shop"));
        assert_eq!(flat.wheelchair.as_deref(), Some("yes"));
        assert_eq!(flat.timezone.as_deref(), Some("Europe/Zurich"));
        assert!(flat.merchant.has_payment_tags());
        assert_eq!(
            flat.merchant.payments().collect::<Vec<_>>(),
            vec!["Lightning", "Cashu"]
        );

        // Overpass-style nested `osm_json.tags` object with `type`/`id`.
        let nested: Details = serde_json::from_value(json!({
            "id": 102,
            "lat": 47.37,
            "lon": 8.55,
            "osm_json": {
                "type": "node",
                "id": 999888,
                "tags": {
                    "name": "Lightning Bakery",
                    "opening_hours": "24/7",
                    "payment:lightning_contactless": "yes",
                    "payment:onchain": "yes"
                }
            }
        }))
        .unwrap();
        assert_eq!(nested.merchant.osm_id.as_deref(), Some("node:999888"));
        assert_eq!(nested.opening_hours.as_deref(), Some("24/7"));
        assert_eq!(
            nested.merchant.payments().collect::<Vec<_>>(),
            vec!["NFC", "On-chain"]
        );
    }

    #[test]
    fn lookup_fields_omits_nonexistent_localized_opening_hours_and_requests_osm_json() {
        let fields = lookup_fields();
        let parts: Vec<&str> = fields.split(',').collect();
        assert!(!parts.contains(&"localized_opening_hours"));
        assert!(parts.contains(&"opening_hours"));
        assert!(parts.contains(&"osm:opening_hours"));
        assert!(parts.contains(&"osm_json"));
    }

    #[test]
    fn details_merge_from_hydrates_untagged_search_row_and_round_trips_merchant() {
        let mut search_row: Details = serde_json::from_value(json!({
            "id": 77,
            "lat": 30.26,
            "lon": -97.74,
            "name": "Austin Coffee",
            "osm_id": "node/12345"
        }))
        .unwrap();
        assert!(!search_row.merchant.has_payment_tags());
        assert!(search_row.opening_hours.is_none());

        let hydrated: Details = serde_json::from_value(json!({
            "id": 77,
            "lat": 30.26,
            "lon": -97.74,
            "osm:opening_hours": "Mo-Su 08:00-19:00",
            "osm_json": {
                "payment:lightning": "yes",
                "payment:onchain": "yes"
            }
        }))
        .unwrap();
        search_row.merge_from(&hydrated);
        assert!(search_row.merchant.has_payment_tags());
        assert_eq!(
            search_row.opening_hours.as_deref(),
            Some("Mo-Su 08:00-19:00")
        );
        assert_eq!(
            search_row.merchant.payments().collect::<Vec<_>>(),
            vec!["Lightning", "On-chain"]
        );

        // Serializing and deserializing `Merchant` preserves flat `osm:payment:*` catalog schema.
        let serialized = serde_json::to_string(&search_row.merchant).unwrap();
        let round_tripped: Merchant = serde_json::from_str(&serialized).unwrap();
        assert_eq!(round_tripped, search_row.merchant);
    }
}
