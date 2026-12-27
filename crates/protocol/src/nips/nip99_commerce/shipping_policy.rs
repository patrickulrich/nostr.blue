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

/// Merchant weight-banded shipping policy (`kind 30406`, `conduit_shipping_table` v1/v2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShippingPolicyTable {
    #[serde(default = "default_policy_version")]
    pub version: u8,
    pub currency: String,
    pub origin_country: String,
    /// v1 policy-level packing allowance (0 in v2, where products carry per-item allowance).
    #[serde(default)]
    pub weight_allowance_grams: u64,
    /// v1 policy-level handling fee in minor units (0 in v2, where products carry per-item handling).
    #[serde(default)]
    pub handling_minor: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domestic: Option<ShippingZoneTable>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub international: Option<ShippingZoneTable>,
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

    /// Normalize country/subdivision/postal fields and sort weight bands ascending.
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
        let normalize_zone = |zone: &ShippingZoneTable| -> Result<ShippingZoneTable, String> {
            let mut rules = Vec::with_capacity(zone.rules.len());
            for rule in &zone.rules {
                let country = rule.country.trim().to_ascii_uppercase();
                if country.len() != 2 || !country.chars().all(|c| c.is_ascii_alphabetic()) {
                    return Err(format!("Invalid rule country '{}'", rule.country));
                }
                if rule.bands.is_empty() {
                    return Err(format!("Rule for {country} has no weight bands"));
                }
                let mut bands = rule.bands.clone();
                bands.sort_compact_by_key(|b| b.max_weight_grams);
                if bands.iter().any(|b| b.max_weight_grams == 0) {
                    return Err("Band max_weight_grams must be > 0".to_string());
                }
                rules.push(ShippingDestinationRule {
                    country,
                    subdivision: rule
                        .subdivision
                        .as_deref()
                        .map(normalize_subdivision)
                        .filter(|s| !s.is_empty()),
                    postal_prefix: rule
                        .postal_prefix
                        .as_deref()
                        .map(normalize_postal)
                        .filter(|s| !s.is_empty()),
                    bands,
                });
            }
            Ok(ShippingZoneTable {
                free_shipping_threshold_minor: zone.free_shipping_threshold_minor,
                rules,
            })
        };
        let domestic = self.domestic.as_ref().map(normalize_zone).transpose()?;
        let international = self
            .international
            .as_ref()
            .map(normalize_zone)
            .transpose()?;
        if domestic.as_ref().is_none_or(|z| z.rules.is_empty())
            && international.as_ref().is_none_or(|z| z.rules.is_empty())
        {
            return Err("Shipping policy must define at least one destination rule".to_string());
        }
        Ok(Self {
            version: self.version,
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

/// Parse an optional weight-banded [`ShippingPolicyTable`] from a `kind 30406` event.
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
    let slice = tags[0];
    let ver: u8 = slice
        .get(1)
        .and_then(|s| s.parse().ok())
        .ok_or("Missing shipping policy table version")?;
    if ver != 1 && ver != 2 {
        return Err(format!("Unsupported shipping policy table version {ver}"));
    }
    let raw_json = slice.get(2).ok_or("Missing shipping policy table JSON")?;
    let mut parsed: ShippingPolicyTable =
        serde_json::from_str(raw_json).map_err(|e| format!("Invalid shipping policy JSON: {e}"))?;
    parsed.version = ver;
    parsed.normalized().map(Some)
}

/// Build compliant `kind 30406` tags for publishing a weight-banded [`ShippingPolicyTable`].
///
/// Intentionally omits top-level `["price", ...]` so flat-only legacy clients do not mischarge band #1.
pub fn build_shipping_policy_tags(
    title: &str,
    policy: &ShippingPolicyTable,
) -> Result<Vec<Tag>, String> {
    let normalized = policy.normalized()?;
    let countries = normalized.advertised_countries();
    let json = serde_json::to_string(&normalized)
        .map_err(|e| format!("Failed to serialize shipping policy: {e}"))?;
    let mut tags = vec![
        Tag::identifier(SHIPPING_POLICY_DTAG),
        Tag::custom("title", vec![title.trim().to_string()]),
        Tag::custom("alt", vec![format!("Shipping policy: {}", title.trim())]),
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
/// `u128` rational arithmetic with half-up rounding `(num * 2 + den) / (den * 2)`.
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

    let numerator = (minor as u128)
        .checked_mul(source.n)
        .and_then(|v| v.checked_mul(target.d))
        .and_then(|v| v.checked_mul(scale_to))
        .ok_or(ShippingQuoteError::InvalidItems)?;
    let denominator = source
        .d
        .checked_mul(target.n)
        .and_then(|v| v.checked_mul(scale_from))
        .ok_or(ShippingQuoteError::InvalidItems)?;
    if denominator == 0 {
        return Err(ShippingQuoteError::InvalidItems);
    }
    let rounded = numerator
        .checked_mul(2)
        .and_then(|v| v.checked_add(denominator))
        .and_then(|v| v.checked_div(denominator.checked_mul(2)?))
        .ok_or(ShippingQuoteError::InvalidItems)?;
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

fn normalize_subdivision(raw: &str) -> String {
    raw.trim()
        .to_ascii_uppercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == ' ')
        .collect::<String>()
        .trim()
        .to_string()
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

    let dest = ShippingDestination {
        country: destination.country.trim().to_ascii_uppercase(),
        subdivision: destination
            .subdivision
            .as_deref()
            .map(normalize_subdivision)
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
        // Top-level price tag MUST be omitted
        assert!(!tags.iter().any(|t| t.kind() == "price"));
        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::Custom(KIND_SHIPPING), "")
            .tags(tags)
            .finalize(&keys)
            .unwrap();
        let parsed = parse_shipping_policy_table(&ev).unwrap().unwrap();
        assert_eq!(parsed.advertised_countries(), vec!["CA", "US"]);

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

        // Postal prefix 995 beats AK subdivision which beats US default
        let q_ak_zip = quote_shipping_policy(
            &parsed,
            std::slice::from_ref(&item),
            &ShippingDestination {
                country: "us".into(),
                subdivision: Some("ak".into()),
                postal_code: Some("99501".into()),
            },
            &rates,
        )
        .unwrap();
        assert_eq!(q_ak_zip.band_price_minor, 1500);
        assert_eq!(q_ak_zip.handling_minor, 150);
        assert_eq!(q_ak_zip.amount_minor, 1650);
        assert_eq!(q_ak_zip.amount_sats, Some(16_500)); // $16.50 @ $100k/BTC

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
}
