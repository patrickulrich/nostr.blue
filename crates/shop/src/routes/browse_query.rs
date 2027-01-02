//! URL-synced browse query parameters for `/marketplace` (`Route::ShopHome`).
//!
//! Mirrors `MapQuery` (`src/routes/map_query.rs`) so shareable deep links,
//! browser Back/Forward, and filter sheets stay strictly synchronized while
//! keeping the bare `/marketplace` URL clean when defaults are active.

use std::fmt;

/// Explicit discovery catalog scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShopCatalogSource {
    All,
    Wot,
    Following,
}

impl ShopCatalogSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Wot => "wot",
            Self::Following => "following",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" | "open" => Some(Self::All),
            "wot" | "network" => Some(Self::Wot),
            "following" | "follows" => Some(Self::Following),
            _ => None,
        }
    }
}

/// Sort options supported in the discovery URL.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShopSortParam {
    #[default]
    Fresh,
    Trusted,
    Newest,
    PriceAsc,
    PriceDesc,
    Rating,
}

impl ShopSortParam {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Trusted => "trusted",
            Self::Newest => "newest",
            Self::PriceAsc => "price_asc",
            Self::PriceDesc => "price_desc",
            Self::Rating => "rating",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fresh" => Some(Self::Fresh),
            "trusted" => Some(Self::Trusted),
            "newest" => Some(Self::Newest),
            "price_asc" | "price-asc" => Some(Self::PriceAsc),
            "price_desc" | "price-desc" => Some(Self::PriceDesc),
            "rating" => Some(Self::Rating),
            _ => None,
        }
    }
}

/// Payment asset facet in the discovery URL.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShopAssetParam {
    #[default]
    All,
    Btc,
    Bch,
    Xsl,
    Fiat,
}

impl ShopAssetParam {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Btc => "btc",
            Self::Bch => "bch",
            Self::Xsl => "xsl",
            Self::Fiat => "fiat",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Some(Self::All),
            "btc" | "sat" | "sats" => Some(Self::Btc),
            "bch" => Some(Self::Bch),
            "xsl" | "scruple" => Some(Self::Xsl),
            "fiat" => Some(Self::Fiat),
            _ => None,
        }
    }
}

/// Physical vs digital product format facet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShopFormatParam {
    #[default]
    All,
    Physical,
    Digital,
}

impl ShopFormatParam {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Physical => "physical",
            Self::Digital => "digital",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Some(Self::All),
            "physical" => Some(Self::Physical),
            "digital" => Some(Self::Digital),
            _ => None,
        }
    }
}

/// Boxed wrapper kept slim inside `crate::route_paths::shop_home_with_query(&(query).to_string())`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShopBrowseQuery(pub Box<ShopBrowseParams>);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShopBrowseParams {
    pub source: Option<ShopCatalogSource>,
    pub q: Option<String>,
    pub sort: Option<ShopSortParam>,
    pub cat: Vec<String>,
    pub merchant: Vec<String>,
    pub asset: Option<ShopAssetParam>,
    pub fmt: Option<ShopFormatParam>,
    pub geo: Option<String>,
    pub geo_label: Option<String>,
    pub instock: bool,
    pub reviewed: bool,
    pub country: Option<String>,
    pub min_sats: Option<u64>,
    pub max_sats: Option<u64>,
    pub cond: Option<String>,
}

impl std::ops::Deref for ShopBrowseQuery {
    type Target = ShopBrowseParams;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for ShopBrowseQuery {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl ShopBrowseQuery {
    pub fn with_category(category: impl Into<String>) -> Self {
        let cat = category.into().trim().to_string();
        let mut q = Self::default();
        if !cat.is_empty() {
            q.cat.push(cat);
        }
        q
    }

    #[allow(dead_code)]
    pub fn with_search(search: impl Into<String>) -> Self {
        let s = search.into().trim().to_string();
        let mut q = Self::default();
        if !s.is_empty() {
            q.q = Some(s);
        }
        q
    }

    /// Number of active non-default browse filters (excluding source/sort/search).
    pub fn active_filter_count(&self) -> usize {
        let mut n = 0usize;
        n += self.cat.len();
        n += self.merchant.len();
        if matches!(
            self.asset,
            Some(
                ShopAssetParam::Btc
                    | ShopAssetParam::Bch
                    | ShopAssetParam::Xsl
                    | ShopAssetParam::Fiat
            )
        ) {
            n += 1;
        }
        if matches!(
            self.fmt,
            Some(ShopFormatParam::Physical | ShopFormatParam::Digital)
        ) {
            n += 1;
        }
        if self.geo.as_deref().is_some_and(|g| !g.is_empty()) {
            n += 1;
        }
        if self.instock {
            n += 1;
        }
        if self.reviewed {
            n += 1;
        }
        if self.country.as_deref().is_some_and(|c| !c.is_empty()) {
            n += 1;
        }
        if self.min_sats.is_some() || self.max_sats.is_some() {
            n += 1;
        }
        if self.cond.as_deref().is_some_and(|c| !c.is_empty()) {
            n += 1;
        }
        n
    }

    pub fn has_any_facet(&self) -> bool {
        self.active_filter_count() > 0 || self.q.as_deref().is_some_and(|s| !s.trim().is_empty())
    }

    pub fn clear_facets(&mut self) {
        self.q = None;
        self.cat.clear();
        self.merchant.clear();
        self.asset = None;
        self.fmt = None;
        self.geo = None;
        self.geo_label = None;
        self.instock = false;
        self.reviewed = false;
        self.country = None;
        self.min_sats = None;
        self.max_sats = None;
        self.cond = None;
    }
}

fn is_valid_geohash_prefix(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 12
        && raw.bytes().all(|b| {
            matches!(
                b,
                b'0'..=b'9'
                    | b'b'..=b'h'
                    | b'j'..=b'k'
                    | b'm'..=b'n'
                    | b'p'..=b'z'
            )
        })
}

fn parse_bool_flag(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
}

fn push_unique_csv(target: &mut Vec<String>, raw: &str) {
    for part in raw.split(',') {
        let trimmed = part.trim();
        if !trimmed.is_empty() && !target.iter().any(|existing| existing.eq_ignore_ascii_case(trimmed)) {
            target.push(trimmed.to_string());
        }
    }
}

impl dioxus::router::FromQuery for ShopBrowseQuery {
    fn from_query(s: &str) -> Self {
        let mut p = ShopBrowseParams::default();
        for (k, v) in url::form_urlencoded::parse(s.as_bytes()) {
            match k.as_ref() {
                "source" => p.source = ShopCatalogSource::parse(&v),
                "q" => {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        p.q = Some(trimmed.to_string());
                    }
                }
                "sort" => {
                    if let Some(sort) = ShopSortParam::parse(&v)
                        && sort != ShopSortParam::Fresh
                    {
                        p.sort = Some(sort);
                    }
                }
                "cat" => push_unique_csv(&mut p.cat, &v),
                "merchant" => push_unique_csv(&mut p.merchant, &v),
                "asset" => {
                    if let Some(asset) = ShopAssetParam::parse(&v)
                        && asset != ShopAssetParam::All
                    {
                        p.asset = Some(asset);
                    }
                }
                "fmt" => {
                    if let Some(fmt) = ShopFormatParam::parse(&v)
                        && fmt != ShopFormatParam::All
                    {
                        p.fmt = Some(fmt);
                    }
                }
                "geo" => {
                    let lower = v.trim().to_ascii_lowercase();
                    if is_valid_geohash_prefix(&lower) {
                        p.geo = Some(lower);
                    }
                }
                "geolabel" => {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        p.geo_label = Some(trimmed.to_string());
                    }
                }
                "instock" => p.instock = parse_bool_flag(&v),
                "reviewed" => p.reviewed = parse_bool_flag(&v),
                "country" => {
                    let upper = v.trim().to_ascii_uppercase();
                    if upper.len() == 2 && upper.chars().all(|c| c.is_ascii_alphabetic()) {
                        p.country = Some(upper);
                    }
                }
                "min" => p.min_sats = v.trim().parse::<u64>().ok(),
                "max" => p.max_sats = v.trim().parse::<u64>().ok(),
                "cond" => {
                    let lower = v.trim().to_ascii_lowercase();
                    if matches!(lower.as_str(), "new" | "used" | "refurbished") {
                        p.cond = Some(lower);
                    }
                }
                _ => {}
            }
        }
        Self(Box::new(p))
    }
}

fn double_encode(v: &str) -> String {
    // Dioxus percent-decodes the complete query string before FromQuery splits fields.
    urlencoding::encode(v).replace('%', "%25")
}

impl fmt::Display for ShopBrowseQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut pairs: Vec<String> = Vec::new();
        if let Some(source) = self.source {
            pairs.push(format!("source={}", source.as_str()));
        }
        if let Some(ref q) = self.q {
            let trimmed = q.trim();
            if !trimmed.is_empty() {
                pairs.push(format!("q={}", double_encode(trimmed)));
            }
        }
        if let Some(sort) = self.sort
            && sort != ShopSortParam::Fresh
        {
            pairs.push(format!("sort={}", sort.as_str()));
        }
        if !self.cat.is_empty() {
            let joined = self.cat.join(",");
            pairs.push(format!("cat={}", double_encode(&joined)));
        }
        if !self.merchant.is_empty() {
            let joined = self.merchant.join(",");
            pairs.push(format!("merchant={}", double_encode(&joined)));
        }
        if let Some(asset) = self.asset
            && asset != ShopAssetParam::All
        {
            pairs.push(format!("asset={}", asset.as_str()));
        }
        if let Some(fmt_param) = self.fmt
            && fmt_param != ShopFormatParam::All
        {
            pairs.push(format!("fmt={}", fmt_param.as_str()));
        }
        if let Some(ref geo) = self.geo
            && is_valid_geohash_prefix(geo)
        {
            pairs.push(format!("geo={geo}"));
        }
        if let Some(ref lbl) = self.geo_label {
            let trimmed = lbl.trim();
            if !trimmed.is_empty() && self.geo.is_some() {
                pairs.push(format!("geolabel={}", double_encode(trimmed)));
            }
        }
        if self.instock {
            pairs.push("instock=1".to_string());
        }
        if self.reviewed {
            pairs.push("reviewed=1".to_string());
        }
        if let Some(ref country) = self.country {
            let upper = country.trim().to_ascii_uppercase();
            if upper.len() == 2 {
                pairs.push(format!("country={upper}"));
            }
        }
        if let Some(min) = self.min_sats {
            pairs.push(format!("min={min}"));
        }
        if let Some(max) = self.max_sats {
            pairs.push(format!("max={max}"));
        }
        if let Some(ref cond) = self.cond
            && !cond.trim().is_empty()
        {
            pairs.push(format!("cond={}", double_encode(cond.trim())));
        }
        f.write_str(&pairs.join("&"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dioxus::prelude::*;

    #[component]
    fn ShopHome(query: ShopBrowseQuery) -> Element {
        let _ = query;
        rsx! {}
    }

    #[derive(Clone, Debug, PartialEq, Routable)]
    enum TestRoute {
        #[route("/marketplace?:..query")]
        ShopHome { query: ShopBrowseQuery },
    }

    #[test]
    fn default_shop_home_url_is_clean() {
        let route = TestRoute::ShopHome {
            query: ShopBrowseQuery::default(),
        };
        let rendered = route.to_string();
        assert_eq!(rendered.parse::<TestRoute>().unwrap(), route);
        assert!(rendered == "/marketplace" || rendered == "/marketplace?");
    }

    #[test]
    fn shop_browse_query_roundtrips_special_chars_and_facets() {
        let query = ShopBrowseQuery(Box::new(ShopBrowseParams {
            source: Some(ShopCatalogSource::Following),
            q: Some("coffee & tea + 100% roast #1".to_string()),
            sort: Some(ShopSortParam::PriceAsc),
            cat: vec!["Food & Drink".to_string(), "Hardware".to_string()],
            merchant: vec!["npub1example".to_string()],
            asset: Some(ShopAssetParam::Btc),
            fmt: Some(ShopFormatParam::Physical),
            geo: Some("9q8y".to_string()),
            geo_label: Some("San Francisco & Bay".to_string()),
            instock: true,
            reviewed: true,
            country: Some("US".to_string()),
            min_sats: Some(5_000),
            max_sats: Some(250_000),
            cond: Some("new".to_string()),
        }));

        let route = TestRoute::ShopHome { query };
        let url = route.to_string();
        let parsed: TestRoute = url.parse().unwrap();
        assert_eq!(parsed, route);
    }

    #[test]
    fn invalid_geohash_and_country_are_ignored() {
        let parsed: TestRoute = "/marketplace?geo=bad!hash&country=USA&instock=1&sort=rating"
            .parse()
            .unwrap();
        let TestRoute::ShopHome { query } = parsed;
        assert!(query.geo.is_none());
        assert!(query.country.is_none());
        assert!(query.instock);
        assert_eq!(query.sort, Some(ShopSortParam::Rating));

        let fiat_parsed: TestRoute = "/marketplace?asset=fiat".parse().unwrap();
        let TestRoute::ShopHome { query: fiat_q } = fiat_parsed;
        assert_eq!(fiat_q.asset, Some(ShopAssetParam::Fiat));
        assert_eq!(fiat_q.active_filter_count(), 1);
    }
}
