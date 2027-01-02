//! Weight-banded Shipping Policy Tables (`kind 30406` v1/v2) with deterministic
//! `u128` exact rational quoting and advisory dimension warnings.

use crate::sort::CompactSortExt;
use nostr::event::{Event, Tag};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use super::product::SourcePriceQuote;
use super::{
    currency_fraction_digits, normalize_currency_identity, SHIPPING_POLICY_DTAG,
    WIRE_TAG_SHIPPING_TABLE,
};

/// Single ascending weight tier within a destination shipping rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShippingWeightBand {
    pub max_weight_grams: u64,
    pub price_minor: u64,
}

/// Destination matching rule (country + optional subdivision + optional postal prefix).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShippingDestinationRule {
    pub country: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subdivision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postal_prefix: Option<String>,
    pub bands: Vec<ShippingWeightBand>,
}

/// Domestic or international table with optional free-shipping subtotal threshold.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShippingZoneTable {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_shipping_threshold_minor: Option<u64>,
    #[serde(default)]
    pub rules: Vec<ShippingDestinationRule>,
}

/// Merchant weight-banded shipping policy (`kind 30406` v1/v2).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShippingPolicyTable {
    #[serde(default = "default_policy_version")]
    pub version: u8,
    #[serde(default)]
    pub title: Option<String>,
    pub currency: String,
    pub origin_country: String,
    /// v1 policy-level packing allowance (forbidden on v2 wire payloads).
    #[serde(default)]
    pub weight_allowance_grams: u64,
    /// v1 policy-level handling fee in minor units (forbidden on v2 wire payloads).
    #[serde(default)]
    pub handling_minor: u64,
    #[serde(default)]
    pub domestic: Option<ShippingZoneTable>,
    #[serde(default)]
    pub international: Option<ShippingZoneTable>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireShippingPolicyV1<'a> {
    version: u8,
    title: &'a str,
    currency: &'a str,
    origin_country: &'a str,
    weight_allowance_grams: u64,
    handling_minor: u64,
    domestic: &'a Option<ShippingZoneTable>,
    international: &'a Option<ShippingZoneTable>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireShippingPolicyV2<'a> {
    version: u8,
    title: &'a str,
    currency: &'a str,
    origin_country: &'a str,
    domestic: &'a Option<ShippingZoneTable>,
    international: &'a Option<ShippingZoneTable>,
}

impl Serialize for ShippingPolicyTable {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let title = self.title.as_deref().map(str::trim).unwrap_or("");
        if self.version == 1 {
            WireShippingPolicyV1 {
                version: 1,
                title,
                currency: &self.currency,
                origin_country: &self.origin_country,
                weight_allowance_grams: self.weight_allowance_grams,
                handling_minor: self.handling_minor,
                domestic: &self.domestic,
                international: &self.international,
            }
            .serialize(serializer)
        } else {
            WireShippingPolicyV2 {
                version: self.version,
                title,
                currency: &self.currency,
                origin_country: &self.origin_country,
                domestic: &self.domestic,
                international: &self.international,
            }
            .serialize(serializer)
        }
    }
}

fn default_policy_version() -> u8 {
    2
}

impl ShippingPolicyTable {
    /// Collect all unique sorted ISO-3166-1 alpha-2 destination countries advertised by this policy.
    pub fn advertised_countries(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for table in [&self.domestic, &self.international].into_iter().flatten() {
            for rule in &table.rules {
                let c = rule.country.trim().to_ascii_uppercase();
                if !c.is_empty() {
                    set.insert(c);
                }
            }
        }
        set.into_iter().collect()
    }

    /// Normalize country/subdivision/postal fields, enforce Open Markets v1/v2
    /// structural invariants (zone partitioning, unique destinations, strictly
    /// increasing weight bands, country-prefixed ISO 3166-2 subdivisions), and
    /// validate band ordering.
    pub fn normalized(&self) -> Result<Self, String> {
        if self.version != 1 && self.version != 2 {
            return Err(format!("Unsupported shipping policy version {}", self.version));
        }
        let currency = normalize_currency_identity(&self.currency);
        if currency.is_empty() {
            return Err("Missing shipping policy currency".to_string());
        }
        let origin_country = self.origin_country.trim().to_ascii_uppercase();
        if origin_country.len() != 2 || !origin_country.chars().all(|c| c.is_ascii_alphabetic()) {
            return Err("Invalid origin country ISO code".to_string());
        }
        let title = self
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let normalize_zone = |zone: &ShippingZoneTable,
                              is_domestic: bool|
         -> Result<ShippingZoneTable, String> {
            let mut rules = Vec::with_capacity(zone.rules.len());
            let mut seen_destinations: BTreeSet<(String, Option<String>, Option<String>)> =
                BTreeSet::new();
            for rule in &zone.rules {
                let country = rule.country.trim().to_ascii_uppercase();
                if country.len() != 2 || !country.chars().all(|c| c.is_ascii_alphabetic()) {
                    return Err(format!("Invalid rule country '{}'", rule.country));
                }
                if is_domestic && country != origin_country {
                    return Err(format!(
                        "Domestic rule country '{country}' must match originCountry '{origin_country}'"
                    ));
                }
                if !is_domestic && country == origin_country {
                    return Err(format!(
                        "International rule country '{country}' must not match originCountry '{origin_country}'"
                    ));
                }
                if rule.bands.is_empty() {
                    return Err(format!("Rule for {country} has no weight bands"));
                }
                let mut bands = rule.bands.clone();
                bands.sort_compact_by_key(|b| b.max_weight_grams);
                let mut prev_max = 0u64;
                for b in &bands {
                    if b.max_weight_grams == 0 {
                        return Err("Band max_weight_grams must be > 0".to_string());
                    }
                    if b.max_weight_grams <= prev_max {
                        return Err(format!(
                            "Rule for {country} has duplicate or non-increasing maxWeightGrams ({})",
                            b.max_weight_grams
                        ));
                    }
                    prev_max = b.max_weight_grams;
                }
                let subdivision = match rule.subdivision.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(raw_sub) => {
                        let norm = normalize_subdivision_for_country(&country, raw_sub);
                        if !is_valid_prefixed_subdivision(&country, &norm) {
                            return Err(format!(
                                "Invalid subdivision '{}' for country '{country}' (expected {country}<CODE>)",
                                raw_sub
                            ));
                        }
                        Some(norm)
                    }
                    None => None,
                };
                let postal_prefix = rule
                    .postal_prefix
                    .as_deref()
                    .map(normalize_postal)
                    .filter(|s| !s.is_empty());
                if !seen_destinations.insert((
                    country.clone(),
                    subdivision.clone(),
                    postal_prefix.clone(),
                )) {
                    return Err(format!(
                        "Duplicate destination rule for {country}/{:?}/{:?}",
                        subdivision, postal_prefix
                    ));
                }
                rules.push(ShippingDestinationRule {
                    country,
                    subdivision,
                    postal_prefix,
                    bands,
                });
            }
            Ok(ShippingZoneTable {
                free_shipping_threshold_minor: zone.free_shipping_threshold_minor,
                rules,
            })
        };
        let domestic = self
            .domestic
            .as_ref()
            .map(|z| normalize_zone(z, true))
            .transpose()?;
        let international = self
            .international
            .as_ref()
            .map(|z| normalize_zone(z, false))
            .transpose()?;
        if domestic.as_ref().is_none_or(|z| z.rules.is_empty())
            && international.as_ref().is_none_or(|z| z.rules.is_empty())
        {
            return Err("Shipping policy must define at least one destination rule".to_string());
        }
        Ok(Self {
            version: self.version,
            title,
            currency,
            origin_country,
            weight_allowance_grams: if self.version == 1 {
                self.weight_allowance_grams
            } else {
                0
            },
            handling_minor: if self.version == 1 {
                self.handling_minor
            } else {
                0
            },
            domestic,
            international,
        })
    }
}

/// Parse an optional weight-banded [`ShippingPolicyTable`] from a `kind 30406` event,
/// enforcing Kind-30406 wire schema & structural invariants.
pub fn parse_shipping_policy_table(event: &Event) -> Result<Option<ShippingPolicyTable>, String> {
    let tags: Vec<&[String]> = event
        .tags
        .iter()
        .map(|t| t.as_slice())
        .filter(|s| s.first().map(String::as_str) == Some(WIRE_TAG_SHIPPING_TABLE))
        .collect();
    if tags.is_empty() {
        return Ok(None);
    }
    if tags.len() > 1 {
        return Err("Duplicate shipping policy table tag".to_string());
    }
    let d_tag = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("d"))
        .and_then(|t| t.as_slice().get(1))
        .map(|s| s.trim())
        .unwrap_or("");
    if d_tag != SHIPPING_POLICY_DTAG {
        return Err(format!(
            "Shipping policy d-tag must be '{SHIPPING_POLICY_DTAG}', got '{d_tag}'"
        ));
    }
    let service_tag = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("service"))
        .and_then(|t| t.as_slice().get(1))
        .map(|s| s.trim())
        .unwrap_or("");
    if !service_tag.eq_ignore_ascii_case("standard") {
        return Err(format!(
            "Shipping policy service tag must be 'standard', got '{service_tag}'"
        ));
    }
    let title_tag = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("title"))
        .and_then(|t| t.as_slice().get(1))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or("Missing required 'title' tag on shipping policy")?;

    let slice = tags[0];
    let ver: u8 = slice
        .get(1)
        .and_then(|s| s.parse().ok())
        .ok_or("Missing shipping policy table version")?;
    if ver != 1 && ver != 2 {
        return Err(format!("Unsupported shipping policy table version {ver}"));
    }
    let raw_json = slice.get(2).ok_or("Missing shipping policy table JSON")?;
    let raw_val: serde_json::Value = serde_json::from_str(raw_json)
        .map_err(|e| format!("Invalid shipping policy JSON: {e}"))?;
    let obj = raw_val
        .as_object()
        .ok_or("Shipping policy JSON payload must be an object")?;
    if ver == 2 && (obj.contains_key("weightAllowanceGrams") || obj.contains_key("handlingMinor")) {
        return Err(
            "v2 shipping policy JSON must not contain v1-only weightAllowanceGrams/handlingMinor"
                .to_string(),
        );
    }
    let mut parsed: ShippingPolicyTable =
        serde_json::from_value(raw_val).map_err(|e| format!("Invalid shipping policy JSON: {e}"))?;
    parsed.version = ver;
    if parsed
        .title
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        parsed.title = Some(title_tag.to_string());
    }
    parsed.normalized().map(Some)
}

/// Build compliant `kind 30406` tags for publishing a weight-banded [`ShippingPolicyTable`].
///
/// Intentionally omits top-level `["price", ...]` (so flat-only legacy clients do not
/// mischarge band #1) and omits non-standard `alt` tags.
pub fn build_shipping_policy_tags(
    title: &str,
    policy: &ShippingPolicyTable,
) -> Result<Vec<Tag>, String> {
    let trimmed_title = title.trim();
    if trimmed_title.is_empty() {
        return Err("Shipping policy title is required".to_string());
    }
    let mut with_title = policy.clone();
    with_title.title = Some(trimmed_title.to_string());
    let normalized = with_title.normalized()?;
    let countries = normalized.advertised_countries();
    let json = serde_json::to_string(&normalized)
        .map_err(|e| format!("Failed to serialize shipping policy: {e}"))?;
    let mut tags = vec![
        Tag::identifier(SHIPPING_POLICY_DTAG),
        Tag::custom("title", vec![trimmed_title.to_string()]),
        Tag::custom("service", vec!["standard".to_string()]),
        Tag::custom(
            WIRE_TAG_SHIPPING_TABLE,
            vec![normalized.version.to_string(), json],
        ),
    ];
    if !countries.is_empty() {
        tags.push(Tag::custom("country", countries));
    }
    Ok(tags)
}

/// Normalized shipping destination for quoting.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShippingDestination {
    pub country: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subdivision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postal_code: Option<String>,
}

/// Fulfillment mode of one item submitted to the shipping policy quoter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QuoteItemFulfillment {
    Shipping,
    Pickup,
    Digital,
}

/// Input line item for [`quote_shipping_policy`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShippingQuoteItem {
    pub is_digital: bool,
    pub fulfillment: QuoteItemFulfillment,
    pub quantity: u32,
    pub weight_grams: Option<u64>,
    pub shipping_weight_allowance_grams: Option<u64>,
    pub shipping_handling: Option<SourcePriceQuote>,
    pub currency: String,
    pub subtotal_minor: u64,
}

/// Frozen exchange rate snapshot for deterministic rational conversion.
/// - `btc_usd`: USD per 1 BTC (e.g. `100_000.0`)
/// - `bch_usd`: optional USD per 1 BCH
/// - `fiat_usd_rates`: USD per 1 unit of fiat currency (e.g. `EUR -> 1.08`, `JPY -> 0.0067`)
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ShippingPricingRates {
    pub btc_usd: Option<f64>,
    pub bch_usd: Option<f64>,
    #[serde(default)]
    pub fiat_usd_rates: BTreeMap<String, f64>,
}

/// Matched rule summary included in a shipping quote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchedShippingRule {
    pub country: String,
    pub subdivision: Option<String>,
    pub postal_prefix: Option<String>,
}

/// Successful deterministic shipping quote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShippingPolicyQuote {
    pub version: u8,
    pub currency: String,
    pub combined_weight_grams: u64,
    pub shipped_subtotal_minor: u64,
    pub band_max_weight_grams: u64,
    pub band_price_minor: u64,
    pub handling_minor: u64,
    pub free_shipping_applied: bool,
    pub amount_minor: u64,
    pub amount_sats: Option<u64>,
    pub destination: ShippingDestination,
    pub rule: MatchedShippingRule,
}

/// Non-quoted outcomes from [`quote_shipping_policy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShippingQuoteError {
    UnsupportedDestination,
    MissingWeight,
    Overweight,
    CurrencyMismatch,
    InvalidItems,
    InvalidPolicy,
    NotRequired,
    RateRequired,
}

/// Exact rational representation `(numerator, denominator)` with `denominator > 0`.
#[derive(Clone, Copy, Debug)]
struct Ratio {
    n: u128,
    d: u128,
}

fn decimal_to_ratio(value: f64) -> Option<Ratio> {
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    // Format with 10 significant fractional digits, strip trailing zeros for exact decimal ratio.
    let s = format!("{value:.10}");
    let (whole, frac_raw) = s.split_once('.').unwrap_or((s.as_str(), ""));
    let frac = frac_raw.trim_end_matches('0');
    let digits = format!("{whole}{frac}");
    let n: u128 = digits.parse().ok()?;
    if n == 0 {
        return None;
    }
    let d: u128 = 10u128.checked_pow(frac.len() as u32)?;
    Some(reduce_ratio(n, d))
}

fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a.max(1)
}

fn reduce_ratio(n: u128, d: u128) -> Ratio {
    let g = gcd_u128(n, d);
    Ratio { n: n / g, d: d / g }
}

fn bitcoin_unit_ratio(currency: &str) -> Option<Ratio> {
    match currency {
        "BTC" => Some(Ratio {
            n: 100_000_000,
            d: 1,
        }),
        "SATS" => Some(Ratio { n: 1, d: 1 }),
        "MSATS" => Some(Ratio { n: 1, d: 1_000 }),
        _ => None,
    }
}

fn bch_unit_ratio(currency: &str) -> Option<Ratio> {
    match currency {
        "BCH" => Some(Ratio {
            n: 100_000_000,
            d: 1,
        }),
        "BCH-SAT" => Some(Ratio { n: 1, d: 1 }),
        _ => None,
    }
}

fn scruple_unit_ratio(currency: &str) -> Option<Ratio> {
    match currency {
        "XSL" => Some(Ratio {
            n: 100_000_000,
            d: 1,
        }),
        "GRAINS" => Some(Ratio { n: 1, d: 1 }),
        _ => None,
    }
}

fn usd_unit_ratio(currency: &str, rates: &ShippingPricingRates) -> Option<Ratio> {
    if currency == "USD" {
        return Some(Ratio { n: 1, d: 1 });
    }
    if let Some(btc_u) = bitcoin_unit_ratio(currency) {
        let btc_usd = decimal_to_ratio(rates.btc_usd?)?;
        return Some(reduce_ratio(
            btc_u.n.checked_mul(btc_usd.n)?,
            btc_u.d.checked_mul(btc_usd.d)?.checked_mul(100_000_000)?,
        ));
    }
    if let Some(bch_u) = bch_unit_ratio(currency) {
        let bch_usd = decimal_to_ratio(rates.bch_usd?)?;
        return Some(reduce_ratio(
            bch_u.n.checked_mul(bch_usd.n)?,
            bch_u.d.checked_mul(bch_usd.d)?.checked_mul(100_000_000)?,
        ));
    }
    let fiat_rate = rates
        .fiat_usd_rates
        .get(currency)
        .copied()
        .filter(|r| r.is_finite() && *r > 0.0)?;
    decimal_to_ratio(fiat_rate)
}

/// Convert `minor` integer units from `from_currency` to `to_currency` using exact
/// `u128` rational arithmetic with pairwise GCD cross-reduction and overflow-free
/// half-up rounding (`quotient + (remainder >= denominator - remainder)`).
pub fn convert_shipping_minor_exact(
    minor: u64,
    from_currency: &str,
    to_currency: &str,
    rates: &ShippingPricingRates,
) -> Result<u64, ShippingQuoteError> {
    let from = normalize_currency_identity(from_currency);
    let to = normalize_currency_identity(to_currency);
    if from == to || minor == 0 {
        return Ok(minor);
    }

    let (source, target) =
        if let (Some(a), Some(b)) = (bitcoin_unit_ratio(&from), bitcoin_unit_ratio(&to)) {
            (a, b)
        } else if let (Some(a), Some(b)) = (bch_unit_ratio(&from), bch_unit_ratio(&to)) {
            (a, b)
        } else if let (Some(a), Some(b)) = (scruple_unit_ratio(&from), scruple_unit_ratio(&to)) {
            (a, b)
        } else {
            let s = usd_unit_ratio(&from, rates).ok_or(ShippingQuoteError::RateRequired)?;
            let t = usd_unit_ratio(&to, rates).ok_or(ShippingQuoteError::RateRequired)?;
            (s, t)
        };

    let scale_to = 10u128
        .checked_pow(currency_fraction_digits(&to))
        .ok_or(ShippingQuoteError::InvalidItems)?;
    let scale_from = 10u128
        .checked_pow(currency_fraction_digits(&from))
        .ok_or(ShippingQuoteError::InvalidItems)?;

    // Cross-cancel common factors across every numerator/denominator pair BEFORE
    // multiplying so shared `10^8`/`10^10` scaling factors cancel out and high-value
    // BTC<->BCH / fiat quotes with full-precision rates never overflow `u128`.
    let mut num_factors = [minor as u128, source.n, target.d, scale_to];
    let mut den_factors = [source.d, target.n, scale_from];
    for nf in &mut num_factors {
        for df in &mut den_factors {
            let g = gcd_u128(*nf, *df);
            if g > 1 {
                *nf /= g;
                *df /= g;
            }
        }
    }

    let numerator = num_factors[0]
        .checked_mul(num_factors[1])
        .and_then(|v| v.checked_mul(num_factors[2]))
        .and_then(|v| v.checked_mul(num_factors[3]))
        .ok_or(ShippingQuoteError::InvalidItems)?;
    let denominator = den_factors[0]
        .checked_mul(den_factors[1])
        .and_then(|v| v.checked_mul(den_factors[2]))
        .ok_or(ShippingQuoteError::InvalidItems)?;
    if denominator == 0 {
        return Err(ShippingQuoteError::InvalidItems);
    }
    let quotient = numerator / denominator;
    let remainder = numerator % denominator;
    let rounded = if remainder >= denominator - remainder {
        quotient
            .checked_add(1)
            .ok_or(ShippingQuoteError::InvalidItems)?
    } else {
        quotient
    };
    u64::try_from(rounded).map_err(|_| ShippingQuoteError::InvalidItems)
}

/// Convert a decimal amount in `currency` to integer minor units (half-up).
pub fn money_to_minor_units(amount: f64, currency: &str) -> Option<u64> {
    if !amount.is_finite() || amount < 0.0 {
        return None;
    }
    let scale = 10_f64.powi(currency_fraction_digits(currency) as i32);
    let minor = (amount * scale).round();
    if !minor.is_finite() || minor < 0.0 || minor > u64::MAX as f64 {
        return None;
    }
    Some(minor as u64)
}

fn is_valid_prefixed_subdivision(country: &str, normalized: &str) -> bool {
    let cc = country.trim().to_ascii_uppercase();
    cc.len() == 2
        && normalized.starts_with(&cc)
        && (3..=8).contains(&normalized.len())
        && normalized.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// Normalize a subdivision (state / province / territory) into canonical
/// country-prefixed ISO 3166-2 compact form (`<CC><SUBDIV>`, matching
/// `/^[A-Z]{2}[A-Z0-9]{1,6}$/`, e.g. `"USAK"`, `"USHI"`, `"CAON"`).
///
/// Accepts full state/province names (`"Alaska"` -> `"USAK"`), bare codes
/// (`"AK"` -> `"USAK"`), hyphenated ISO 3166-2 (`"US-AK"` -> `"USAK"`), or
/// already-prefixed compact codes (`"USAK"` -> `"USAK"`).
pub fn normalize_subdivision_for_country(country: &str, raw: &str) -> String {
    let cc = country.trim().to_ascii_uppercase();
    let trimmed = raw.trim();
    if trimmed.is_empty() || cc.len() != 2 || !cc.bytes().all(|b| b.is_ascii_alphabetic()) {
        return String::new();
    }

    // 1. Check hyphenated ISO 3166-2 first (`US-AK`, `CA-ON`, `AU-NSW`, `DE-BY`).
    if let Some((prefix, rest)) = trimmed.split_once('-') {
        let p = prefix.trim().to_ascii_uppercase();
        let r: String = rest
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_uppercase())
            .collect();
        if p == cc && (1..=6).contains(&r.len()) {
            return format!("{cc}{r}");
        }
    }

    // 2. Normalize full names for common multi-region countries before compacting.
    let collapsed_name: String = trimmed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let named_code: Option<&'static str> = match cc.as_str() {
        "US" => match collapsed_name.as_str() {
            "alabama" => Some("AL"),
            "alaska" => Some("AK"),
            "arizona" => Some("AZ"),
            "arkansas" => Some("AR"),
            "california" => Some("CA"),
            "colorado" => Some("CO"),
            "connecticut" => Some("CT"),
            "delaware" => Some("DE"),
            "district of columbia" | "washington dc" | "washington, dc" | "washington d.c." => Some("DC"),
            "florida" => Some("FL"),
            "georgia" => Some("GA"),
            "hawaii" | "hawai'i" => Some("HI"),
            "idaho" => Some("ID"),
            "illinois" => Some("IL"),
            "indiana" => Some("IN"),
            "iowa" => Some("IA"),
            "kansas" => Some("KS"),
            "kentucky" => Some("KY"),
            "louisiana" => Some("LA"),
            "maine" => Some("ME"),
            "maryland" => Some("MD"),
            "massachusetts" => Some("MA"),
            "michigan" => Some("MI"),
            "minnesota" => Some("MN"),
            "mississippi" => Some("MS"),
            "missouri" => Some("MO"),
            "montana" => Some("MT"),
            "nebraska" => Some("NE"),
            "nevada" => Some("NV"),
            "new hampshire" => Some("NH"),
            "new jersey" => Some("NJ"),
            "new mexico" => Some("NM"),
            "new york" => Some("NY"),
            "north carolina" => Some("NC"),
            "north dakota" => Some("ND"),
            "ohio" => Some("OH"),
            "oklahoma" => Some("OK"),
            "oregon" => Some("OR"),
            "pennsylvania" => Some("PA"),
            "rhode island" => Some("RI"),
            "south carolina" => Some("SC"),
            "south dakota" => Some("SD"),
            "tennessee" => Some("TN"),
            "texas" => Some("TX"),
            "utah" => Some("UT"),
            "vermont" => Some("VT"),
            "virginia" => Some("VA"),
            "washington" => Some("WA"),
            "west virginia" => Some("WV"),
            "wisconsin" => Some("WI"),
            "wyoming" => Some("WY"),
            "puerto rico" => Some("PR"),
            "guam" => Some("GU"),
            "american samoa" => Some("AS"),
            "u.s. virgin islands" | "us virgin islands" | "virgin islands" => Some("VI"),
            "northern mariana islands" => Some("MP"),
            _ => None,
        },
        "CA" => match collapsed_name.as_str() {
            "alberta" => Some("AB"),
            "british columbia" => Some("BC"),
            "manitoba" => Some("MB"),
            "new brunswick" => Some("NB"),
            "newfoundland and labrador" | "newfoundland" => Some("NL"),
            "northwest territories" => Some("NT"),
            "nova scotia" => Some("NS"),
            "nunavut" => Some("NU"),
            "ontario" => Some("ON"),
            "prince edward island" => Some("PE"),
            "quebec" | "québec" => Some("QC"),
            "saskatchewan" => Some("SK"),
            "yukon" => Some("YT"),
            _ => None,
        },
        "AU" => match collapsed_name.as_str() {
            "australian capital territory" => Some("ACT"),
            "new south wales" => Some("NSW"),
            "northern territory" => Some("NT"),
            "queensland" => Some("QLD"),
            "south australia" => Some("SA"),
            "tasmania" => Some("TAS"),
            "victoria" => Some("VIC"),
            "western australia" => Some("WA"),
            _ => None,
        },
        "GB" => match collapsed_name.as_str() {
            "england" => Some("ENG"),
            "northern ireland" => Some("NIR"),
            "scotland" => Some("SCT"),
            "wales" => Some("WLS"),
            _ => None,
        },
        "DE" => match collapsed_name.as_str() {
            "baden-wuerttemberg" | "baden-württemberg" => Some("BW"),
            "bavaria" | "bayern" => Some("BY"),
            "berlin" => Some("BE"),
            "brandenburg" => Some("BB"),
            "bremen" => Some("HB"),
            "hamburg" => Some("HH"),
            "hesse" | "hessen" => Some("HE"),
            "lower saxony" | "niedersachsen" => Some("NI"),
            "mecklenburg-vorpommern" => Some("MV"),
            "north rhine-westphalia" | "nordrhein-westfalen" => Some("NW"),
            "rhineland-palatinate" | "rheinland-pfalz" => Some("RP"),
            "saarland" => Some("SL"),
            "saxony" | "sachsen" => Some("SN"),
            "saxony-anhalt" | "sachsen-anhalt" => Some("ST"),
            "schleswig-holstein" => Some("SH"),
            "thuringia" | "thüringen" => Some("TH"),
            _ => None,
        },
        _ => None,
    };
    if let Some(code) = named_code {
        return format!("{cc}{code}");
    }

    // 3. Compact alphanumeric form: already prefixed (`USAK`) or bare (`AK` -> `USAK`).
    let compact: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if compact.is_empty() {
        return String::new();
    }
    if compact.starts_with(&cc) && (3..=8).contains(&compact.len()) {
        return compact;
    }
    if (1..=6).contains(&compact.len()) {
        return format!("{cc}{compact}");
    }
    compact
}

fn normalize_postal(raw: &str) -> String {
    raw.trim()
        .to_ascii_uppercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

/// Deterministic weight-banded shipping quote calculation matching Open Markets v1/v2 rules.
pub fn quote_shipping_policy(
    policy: &ShippingPolicyTable,
    items: &[ShippingQuoteItem],
    destination: &ShippingDestination,
    rates: &ShippingPricingRates,
) -> Result<ShippingPolicyQuote, ShippingQuoteError> {
    let policy = policy
        .normalized()
        .map_err(|_| ShippingQuoteError::InvalidPolicy)?;
    let shippable: Vec<&ShippingQuoteItem> = items
        .iter()
        .filter(|i| {
            !i.is_digital
                && i.fulfillment != QuoteItemFulfillment::Pickup
                && i.fulfillment != QuoteItemFulfillment::Digital
        })
        .collect();
    if shippable.is_empty() {
        return Err(ShippingQuoteError::NotRequired);
    }
    if policy.version == 1
        && shippable
            .iter()
            .any(|i| normalize_currency_identity(&i.currency) != policy.currency)
    {
        return Err(ShippingQuoteError::CurrencyMismatch);
    }
    for item in &shippable {
        if item.quantity == 0 {
            return Err(ShippingQuoteError::InvalidItems);
        }
        if item.weight_grams.is_none_or(|w| w == 0) {
            return Err(ShippingQuoteError::MissingWeight);
        }
        if policy.version == 1
            && (item.shipping_weight_allowance_grams.is_some() || item.shipping_handling.is_some())
        {
            return Err(ShippingQuoteError::InvalidItems);
        }
    }

    let dest_country = destination.country.trim().to_ascii_uppercase();
    let dest = ShippingDestination {
        country: dest_country.clone(),
        subdivision: destination
            .subdivision
            .as_deref()
            .map(|s| normalize_subdivision_for_country(&dest_country, s))
            .filter(|s| !s.is_empty()),
        postal_code: destination
            .postal_code
            .as_deref()
            .map(normalize_postal)
            .filter(|s| !s.is_empty()),
    };

    let zone = if dest.country == policy.origin_country {
        policy.domestic.as_ref()
    } else {
        policy.international.as_ref()
    };
    let Some(zone) = zone else {
        return Err(ShippingQuoteError::UnsupportedDestination);
    };

    let mut matching_rules: Vec<&ShippingDestinationRule> = zone
        .rules
        .iter()
        .filter(|rule| {
            rule.country == dest.country
                && rule
                    .subdivision
                    .as_ref()
                    .is_none_or(|s| dest.subdivision.as_ref() == Some(s))
                && rule.postal_prefix.as_ref().is_none_or(|prefix| {
                    dest.postal_code
                        .as_ref()
                        .is_some_and(|p| p.starts_with(prefix))
                })
        })
        .collect();
    matching_rules.sort_compact_by(|a, b| {
        let pa = a.postal_prefix.as_ref().map_or(0, String::len);
        let pb = b.postal_prefix.as_ref().map_or(0, String::len);
        pb.cmp(&pa)
            .then_with(|| b.subdivision.is_some().cmp(&a.subdivision.is_some()))
    });
    let Some(rule) = matching_rules.first().copied() else {
        return Err(ShippingQuoteError::UnsupportedDestination);
    };

    let mut combined_weight_grams: u64 = if policy.version == 1 {
        policy.weight_allowance_grams
    } else {
        0
    };
    for item in &shippable {
        let base_w = item.weight_grams.ok_or(ShippingQuoteError::MissingWeight)?;
        let allowance = if policy.version == 2 {
            item.shipping_weight_allowance_grams.unwrap_or(0)
        } else {
            0
        };
        let unit_w = base_w
            .checked_add(allowance)
            .ok_or(ShippingQuoteError::InvalidItems)?;
        let line_w = unit_w
            .checked_mul(item.quantity as u64)
            .ok_or(ShippingQuoteError::InvalidItems)?;
        combined_weight_grams = combined_weight_grams
            .checked_add(line_w)
            .ok_or(ShippingQuoteError::InvalidItems)?;
    }

    let needs_subtotal = policy.version == 1 || zone.free_shipping_threshold_minor.is_some();
    let mut shipped_subtotal_minor: u64 = 0;
    let mut handling_minor: u64 = if policy.version == 1 {
        policy.handling_minor
    } else {
        0
    };

    for item in &shippable {
        if needs_subtotal {
            let conv = if policy.version == 1 {
                item.subtotal_minor
            } else {
                convert_shipping_minor_exact(
                    item.subtotal_minor,
                    &item.currency,
                    &policy.currency,
                    rates,
                )?
            };
            shipped_subtotal_minor = shipped_subtotal_minor
                .checked_add(conv)
                .ok_or(ShippingQuoteError::InvalidItems)?;
        }
        if policy.version == 2
            && let Some(ref handling) = item.shipping_handling
        {
            if normalize_currency_identity(&handling.currency)
                != normalize_currency_identity(&item.currency)
                || normalize_currency_identity(&handling.currency)
                    != normalize_currency_identity(&handling.normalized_currency)
            {
                return Err(ShippingQuoteError::InvalidItems);
            }
            let unit_minor = money_to_minor_units(handling.amount, &handling.currency)
                .ok_or(ShippingQuoteError::InvalidItems)?;
            let line_minor = unit_minor
                .checked_mul(item.quantity as u64)
                .ok_or(ShippingQuoteError::InvalidItems)?;
            let conv = convert_shipping_minor_exact(
                line_minor,
                &handling.currency,
                &policy.currency,
                rates,
            )?;
            handling_minor = handling_minor
                .checked_add(conv)
                .ok_or(ShippingQuoteError::InvalidItems)?;
        }
    }

    let Some(band) = rule
        .bands
        .iter()
        .find(|b| combined_weight_grams <= b.max_weight_grams)
    else {
        return Err(ShippingQuoteError::Overweight);
    };

    let free_shipping_applied = zone
        .free_shipping_threshold_minor
        .is_some_and(|threshold| shipped_subtotal_minor >= threshold);
    let amount_minor = if free_shipping_applied {
        0
    } else {
        band.price_minor
            .checked_add(handling_minor)
            .ok_or(ShippingQuoteError::InvalidPolicy)?
    };

    let amount_sats = convert_shipping_minor_exact(amount_minor, &policy.currency, "SATS", rates).ok();

    Ok(ShippingPolicyQuote {
        version: policy.version,
        currency: policy.currency,
        combined_weight_grams,
        shipped_subtotal_minor,
        band_max_weight_grams: band.max_weight_grams,
        band_price_minor: band.price_minor,
        handling_minor,
        free_shipping_applied,
        amount_minor,
        amount_sats,
        destination: dest,
        rule: MatchedShippingRule {
            country: rule.country.clone(),
            subdivision: rule.subdivision.clone(),
            postal_prefix: rule.postal_prefix.clone(),
        },
    })
}

/// Advisory-only package dimension warnings (never blocks quoting or checkout).
pub fn shipping_dimension_warnings(
    weight_grams: Option<u64>,
    dimensions_cm: Option<(f64, f64, f64)>,
) -> Vec<&'static str> {
    let Some((l, w, h)) = dimensions_cm else {
        return Vec::new();
    };
    let volume = l * w * h;
    let mut warnings = Vec::new();
    if l.max(w).max(h) > 100.0 {
        warnings.push("A dimension exceeds 100 cm. Consider extra packing weight or handling.");
    }
    if volume > 100_000.0 {
        warnings.push("This item is bulky. Consider extra packing weight or handling.");
    }
    if let Some(weight) = weight_grams
        && volume > 0.0
        && (weight as f64) / volume < 0.1
    {
        warnings.push("This item is light for its size. Consider extra packing weight or handling.");
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nips::nip99_commerce::KIND_SHIPPING;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind};
    use nostr::key::Keys;

    fn sample_policy() -> ShippingPolicyTable {
        ShippingPolicyTable {
            version: 2,
            title: Some("Standard Policy".into()),
            currency: "USD".into(),
            origin_country: "US".into(),
            weight_allowance_grams: 0,
            handling_minor: 0,
            domestic: Some(ShippingZoneTable {
                free_shipping_threshold_minor: Some(10_000), // $100
                rules: vec![
                    ShippingDestinationRule {
                        country: "US".into(),
                        subdivision: None,
                        postal_prefix: None,
                        bands: vec![
                            ShippingWeightBand {
                                max_weight_grams: 500,
                                price_minor: 600,
                            },
                            ShippingWeightBand {
                                max_weight_grams: 2000,
                                price_minor: 1200,
                            },
                        ],
                    },
                    ShippingDestinationRule {
                        country: "US".into(),
                        subdivision: Some("AK".into()),
                        postal_prefix: None,
                        bands: vec![ShippingWeightBand {
                            max_weight_grams: 2000,
                            price_minor: 1900,
                        }],
                    },
                    ShippingDestinationRule {
                        country: "US".into(),
                        subdivision: Some("AK".into()),
                        postal_prefix: Some("995".into()),
                        bands: vec![ShippingWeightBand {
                            max_weight_grams: 2000,
                            price_minor: 1500,
                        }],
                    },
                ],
            }),
            international: Some(ShippingZoneTable {
                free_shipping_threshold_minor: None,
                rules: vec![ShippingDestinationRule {
                    country: "CA".into(),
                    subdivision: None,
                    postal_prefix: None,
                    bands: vec![ShippingWeightBand {
                        max_weight_grams: 1000,
                        price_minor: 2200,
                    }],
                }],
            }),
        }
    }

    #[test]
    fn test_shipping_policy_roundtrip_and_precedence() {
        let policy = sample_policy();
        let tags = build_shipping_policy_tags("Standard Policy", &policy).unwrap();
        // Top-level price tag and non-standard alt tag MUST be omitted
        assert!(!tags.iter().any(|t| t.kind() == "price"));
        assert!(!tags.iter().any(|t| t.kind() == "alt"));
        let table_json = tags
            .iter()
            .find(|t| t.as_slice().first().map(String::as_str) == Some(WIRE_TAG_SHIPPING_TABLE))
            .and_then(|t| t.as_slice().get(2))
            .expect("shipping table JSON tag");
        let wire: serde_json::Value = serde_json::from_str(table_json).unwrap();
        assert_eq!(wire.get("title").and_then(|v| v.as_str()), Some("Standard Policy"));
        assert!(wire.get("weightAllowanceGrams").is_none());
        assert!(wire.get("handlingMinor").is_none());
        // Subdivisions serialize in canonical country-prefixed ISO 3166-2 form ("USAK").
        assert_eq!(
            wire["domestic"]["rules"][1]["subdivision"].as_str(),
            Some("USAK")
        );

        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::Custom(KIND_SHIPPING), "")
            .tags(tags)
            .finalize(&keys)
            .unwrap();
        let parsed = parse_shipping_policy_table(&ev).unwrap().unwrap();
        assert_eq!(parsed.advertised_countries(), vec!["CA", "US"]);
        assert_eq!(parsed.title.as_deref(), Some("Standard Policy"));

        // Verify explicit null emission when international is absent
        let mut domestic_only = policy.clone();
        domestic_only.international = None;
        let dom_tags = build_shipping_policy_tags("Domestic Only", &domestic_only).unwrap();
        let dom_json = dom_tags
            .iter()
            .find(|t| t.as_slice().first().map(String::as_str) == Some(WIRE_TAG_SHIPPING_TABLE))
            .and_then(|t| t.as_slice().get(2))
            .unwrap();
        let dom_wire: serde_json::Value = serde_json::from_str(dom_json).unwrap();
        assert!(dom_wire.as_object().unwrap().contains_key("international"));
        assert!(dom_wire.get("international").unwrap().is_null());

        let rates = ShippingPricingRates {
            btc_usd: Some(100_000.0),
            ..Default::default()
        };
        let item = ShippingQuoteItem {
            is_digital: false,
            fulfillment: QuoteItemFulfillment::Shipping,
            quantity: 1,
            weight_grams: Some(400),
            shipping_weight_allowance_grams: Some(50),
            shipping_handling: Some(SourcePriceQuote {
                amount: 1.5,
                currency: "USD".into(),
                normalized_currency: "USD".into(),
            }),
            currency: "USD".into(),
            subtotal_minor: 5_000,
        };

        // Full state name "Alaska" or bare "ak" or "US-AK" matches "USAK" remote rate!
        let q_alaska_full = quote_shipping_policy(
            &parsed,
            std::slice::from_ref(&item),
            &ShippingDestination {
                country: "us".into(),
                subdivision: Some("Alaska".into()),
                postal_code: None,
            },
            &rates,
        )
        .unwrap();
        assert_eq!(q_alaska_full.band_price_minor, 1900);
        assert_eq!(q_alaska_full.rule.subdivision.as_deref(), Some("USAK"));

        // Postal prefix 995 beats AK subdivision which beats US default
        let q_ak_zip = quote_shipping_policy(
            &parsed,
            std::slice::from_ref(&item),
            &ShippingDestination {
                country: "us".into(),
                subdivision: Some("US-AK".into()),
                postal_code: Some("99501".into()),
            },
            &rates,
        )
        .unwrap();
        assert_eq!(q_ak_zip.band_price_minor, 1500);
        assert_eq!(q_ak_zip.handling_minor, 150);
        assert_eq!(q_ak_zip.amount_minor, 1650);
        assert_eq!(q_ak_zip.amount_sats, Some(16_500)); // $16.50 @ $100k/BTC

        // Structural validation rejects forbidden v2 fields, wrong d-tag, and cross-zone countries
        let mut bad_zone = policy.clone();
        bad_zone.domestic.as_mut().unwrap().rules[0].country = "CA".into();
        assert!(bad_zone.normalized().is_err());

        let v2_with_v1_fields = EventBuilder::new(Kind::Custom(KIND_SHIPPING), "")
            .tags(vec![
                Tag::identifier(SHIPPING_POLICY_DTAG),
                Tag::custom("title", vec!["Bad v2".to_string()]),
                Tag::custom("service", vec!["standard".to_string()]),
                Tag::custom(
                    WIRE_TAG_SHIPPING_TABLE,
                    vec![
                        "2".to_string(),
                        r#"{"version":2,"title":"Bad v2","currency":"USD","originCountry":"US","weightAllowanceGrams":10,"domestic":{"rules":[{"country":"US","bands":[{"maxWeightGrams":500,"priceMinor":500}]}]},"international":null}"#.to_string(),
                    ],
                ),
            ])
            .finalize(&keys)
            .unwrap();
        assert!(parse_shipping_policy_table(&v2_with_v1_fields).is_err());

        // Free shipping kicks in at $100 subtotal
        let mut big = item.clone();
        big.subtotal_minor = 10_000;
        let q_free = quote_shipping_policy(
            &parsed,
            &[big],
            &ShippingDestination {
                country: "US".into(),
                subdivision: None,
                postal_code: None,
            },
            &rates,
        )
        .unwrap();
        assert!(q_free.free_shipping_applied);
        assert_eq!(q_free.amount_minor, 0);
        assert_eq!(q_free.amount_sats, Some(0));

        // Pickup items require no shipping
        let mut pickup = item.clone();
        pickup.fulfillment = QuoteItemFulfillment::Pickup;
        assert_eq!(
            quote_shipping_policy(
                &parsed,
                &[pickup],
                &ShippingDestination {
                    country: "US".into(),
                    ..Default::default()
                },
                &rates
            ),
            Err(ShippingQuoteError::NotRequired)
        );
    }

    #[test]
    fn test_dimension_warnings() {
        let warns = shipping_dimension_warnings(Some(500), Some((120.0, 50.0, 20.0)));
        assert_eq!(warns.len(), 3);
    }

    #[test]
    fn test_convert_shipping_minor_exact_high_value_btc_bch_does_not_overflow() {
        // Worst-case non-round 10-decimal live rates (odd non-5 10th fractional digit)
        // previously overflowed `u128` above ~$170 USD in `BCH-SAT <-> SATS` conversions.
        let rates = ShippingPricingRates {
            btc_usd: Some(97_123.1234567891),
            bch_usd: Some(412.9876543213),
            fiat_usd_rates: BTreeMap::from([("USD".to_string(), 1.0)]),
        };

        // ~$250 USD in SATS -> BCH-SAT (previously overflowed `u128`!)
        let sats_250_usd = 257_405u64;
        let bch_sats = convert_shipping_minor_exact(sats_250_usd, "SATS", "BCH-SAT", &rates)
            .expect("$250 SATS -> BCH-SAT must not overflow");
        let expected_bch_250 =
            ((sats_250_usd as f64) * 97_123.1234567891 / 412.9876543213).round() as u64;
        assert!(bch_sats.abs_diff(expected_bch_250) <= 1);

        // ~$10,000 USD in BCH-SAT -> SATS (24.21+ BCH -> BTC sats)
        let bch_10k_usd = 2_421_380_000u64;
        let btc_sats = convert_shipping_minor_exact(bch_10k_usd, "BCH-SAT", "SATS", &rates)
            .expect("$10,000 BCH-SAT -> SATS must not overflow");
        let expected_btc_10k =
            ((bch_10k_usd as f64) * 412.9876543213 / 97_123.1234567891).round() as u64;
        assert!(btc_sats.abs_diff(expected_btc_10k) <= 1);

        // Exact half-up tie check (5 / 2 = 2.5 -> 3)
        let tie_rates = ShippingPricingRates {
            btc_usd: Some(200_000.0),
            bch_usd: Some(100_000.0),
            fiat_usd_rates: BTreeMap::from([("USD".to_string(), 1.0)]),
        };
        assert_eq!(
            convert_shipping_minor_exact(5, "BCH-SAT", "SATS", &tie_rates).unwrap(),
            3
        );
        assert_eq!(
            convert_shipping_minor_exact(4, "BCH-SAT", "SATS", &tie_rates).unwrap(),
            2
        );
    }
}
