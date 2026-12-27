//! NIP-99 / Open Markets Product Listing (`kind 30402`) pure primitives:
//! canonical `ListingStatus` precedence, strict price admission, NIP-92 `imeta`
//! media merging, `shipping_option` extra-cost parsing, per-item shipping
//! adjustments, and weight/dimension normalization.

use crate::sort::CompactSortExt;
use crate::validation::is_valid_http_url;
use nostr::event::Event;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use super::{normalize_currency_identity, WIRE_TAG_SHIPPING_ADJUSTMENTS};

const MAX_PREVIEW_IMAGES: usize = 8;

/// Canonical availability & visibility status for a `kind 30402` product listing.
///
/// Precedence order:
/// 1. Explicit `status` tag (`sold`, `ended`, `inactive`, `deleted`)
/// 2. `stock == Some(0)` (exempting `type == variable` parent listings, whose child
///    variations hold actual inventory)
/// 3. `visibility == "hidden"` → `Unlisted` (excluded from public browse; still directly
///    addressable via `naddr` or authorized collections)
/// 4. `visibility == "pre-order"` → `PreOrder`
/// 5. Otherwise `Active`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListingStatus {
    Active,
    PreOrder,
    Unlisted,
    OutOfStock,
    Sold,
    Ended,
    Inactive,
    Deleted,
}

impl ListingStatus {
    /// Whether this listing should appear in public browse feeds by default.
    pub const fn is_browse_visible(self) -> bool {
        matches!(self, Self::Active | Self::PreOrder | Self::OutOfStock)
    }

    /// Whether a shopper can currently purchase this listing (directly or from browse).
    pub const fn is_purchasable(self) -> bool {
        matches!(self, Self::Active | Self::PreOrder | Self::Unlisted)
    }

    /// Compact badge label, or `None` for normal `Active` listings.
    pub const fn badge_label(self) -> Option<&'static str> {
        match self {
            Self::Active => None,
            Self::PreOrder => Some("Pre-Order"),
            Self::Unlisted => Some("Unlisted"),
            Self::OutOfStock => Some("Sold Out"),
            Self::Sold => Some("Sold"),
            Self::Ended => Some("Ended"),
            Self::Inactive => Some("Inactive"),
            Self::Deleted => Some("Deleted"),
        }
    }
}

/// Resolve canonical [`ListingStatus`] from raw listing fields.
pub fn resolve_listing_status(
    status_tag: Option<&str>,
    visibility_tag: Option<&str>,
    stock: Option<u32>,
    is_variable_parent: bool,
) -> ListingStatus {
    if let Some(status) = status_tag.map(|s| s.trim().to_ascii_lowercase()) {
        match status.as_str() {
            "sold" => return ListingStatus::Sold,
            "ended" | "expired" => return ListingStatus::Ended,
            "inactive" | "paused" | "draft" => return ListingStatus::Inactive,
            "deleted" | "removed" => return ListingStatus::Deleted,
            _ => {}
        }
    }
    if !is_variable_parent && stock == Some(0) {
        return ListingStatus::OutOfStock;
    }
    if let Some(vis) = visibility_tag.map(|s| s.trim().to_ascii_lowercase()) {
        match vis.as_str() {
            "hidden" | "unlisted" => return ListingStatus::Unlisted,
            "pre-order" | "preorder" => return ListingStatus::PreOrder,
            _ => {}
        }
    }
    ListingStatus::Active
}

/// Parsed product image merging `image` tags and NIP-92 `imeta` metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedProductImage {
    pub url: String,
    pub dimensions: Option<String>,
    pub sort_order: Option<i32>,
    pub alt: Option<String>,
    pub blurhash: Option<String>,
    pub mime: Option<String>,
}

struct ImetaMediaMeta {
    dim: Option<String>,
    alt: Option<String>,
    blurhash: Option<String>,
    mime: Option<String>,
}

/// Parse `image` and NIP-92 `imeta` tags on a `kind 30402` event, enforcing HTTP(S)
/// URL validation, preserving `sort_order` stably, and merging `alt`/`dim`/`blurhash`/`m`.
pub fn parse_product_media_tags(event: &Event) -> Vec<ParsedProductImage> {
    let mut imeta_by_url: HashMap<String, ImetaMediaMeta> = HashMap::new();
    let mut imeta_order: Vec<String> = Vec::new();

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) != Some("imeta") {
            continue;
        }
        let mut url = None;
        let mut dim = None;
        let mut alt = None;
        let mut blurhash = None;
        let mut mime = None;
        for entry in slice.iter().skip(1) {
            if let Some((k, v)) = entry.split_once(' ') {
                let v = v.trim();
                if v.is_empty() {
                    continue;
                }
                match k.trim() {
                    "url" => url = Some(v.to_string()),
                    "dim" => dim = Some(v.to_string()),
                    "alt" => alt = Some(v.chars().take(300).collect()),
                    "blurhash" => blurhash = Some(v.to_string()),
                    "m" => mime = Some(v.to_string()),
                    _ => {}
                }
            }
        }
        if let Some(u) = url.filter(|u| is_safe_media_url(u)) {
            if !imeta_by_url.contains_key(&u) {
                imeta_order.push(u.clone());
            }
            imeta_by_url.insert(
                u,
                ImetaMediaMeta {
                    dim,
                    alt,
                    blurhash,
                    mime,
                },
            );
        }
    }

    let mut entries: Vec<(usize, ParsedProductImage)> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();

    for (idx, tag) in event.tags.iter().enumerate() {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) != Some("image") {
            continue;
        }
        let Some(raw_url) = slice.get(1).map(|s| s.trim()) else {
            continue;
        };
        if !is_safe_media_url(raw_url) {
            continue;
        }
        let url = raw_url.to_string();
        let dimensions = slice
            .get(2)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let sort_order = slice.get(3).and_then(|s| s.trim().parse::<i32>().ok());
        let imeta = imeta_by_url.get(&url);
        let item = ParsedProductImage {
            url: url.clone(),
            dimensions: dimensions.or_else(|| imeta.and_then(|m| m.dim.clone())),
            sort_order,
            alt: imeta.and_then(|m| m.alt.clone()),
            blurhash: imeta.and_then(|m| m.blurhash.clone()),
            mime: imeta.and_then(|m| m.mime.clone()),
        };
        if let Some(&pos) = seen.get(&url) {
            // Merge missing fields if duplicate URL appears.
            let existing = &mut entries[pos].1;
            if existing.dimensions.is_none() {
                existing.dimensions = item.dimensions;
            }
            if existing.sort_order.is_none() {
                existing.sort_order = item.sort_order;
            }
        } else {
            seen.insert(url, entries.len());
            entries.push((idx, item));
        }
    }

    // Append `imeta`-only images not duplicated in `image` tags.
    let base_idx = event.tags.len();
    for (offset, url) in imeta_order.into_iter().enumerate() {
        if seen.contains_key(&url) {
            continue;
        }
        if let Some(meta) = imeta_by_url.remove(&url) {
            seen.insert(url.clone(), entries.len());
            entries.push((
                base_idx + offset,
                ParsedProductImage {
                    url,
                    dimensions: meta.dim,
                    sort_order: None,
                    alt: meta.alt,
                    blurhash: meta.blurhash,
                    mime: meta.mime,
                },
            ));
        }
    }

    entries.sort_compact_by_key(|(idx, img)| (img.sort_order.unwrap_or(i32::MAX), *idx));
    entries
        .into_iter()
        .take(MAX_PREVIEW_IMAGES)
        .map(|(_, img)| img)
        .collect()
}

fn is_safe_media_url(url: &str) -> bool {
    let trimmed = url.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 2_048
        && !trimmed.chars().any(|c| c.is_control())
        && is_valid_http_url(trimmed)
}

/// Strictly parsed `price` tag value (`["price", decimal, currency, freq?]`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignedPriceTag {
    pub amount: f64,
    pub currency: String,
    pub frequency: Option<String>,
}

/// Strict price admission check for `kind 30402`:
/// - Requires exactly ONE `price` tag
/// - Amount must be a canonical non-negative decimal (`0` or `[1-9]\d*(.\d+)?`)
/// - Rejects conflicting legacy JSON `content.price` / `content.priceSats` / `content.sourcePrice`
pub fn parse_signed_product_price_strict(event: &Event) -> Result<SignedPriceTag, String> {
    let price_tags: Vec<&[String]> = event
        .tags
        .iter()
        .map(|t| t.as_slice())
        .filter(|s| s.first().map(String::as_str) == Some("price"))
        .collect();
    if price_tags.len() != 1 {
        return Err(format!(
            "Expected exactly 1 price tag, found {}",
            price_tags.len()
        ));
    }
    let slice = price_tags[0];
    let raw_amount = slice.get(1).map(|s| s.trim()).unwrap_or("");
    if !is_non_negative_decimal(raw_amount) {
        return Err(format!("Malformed price decimal: '{raw_amount}'"));
    }
    let amount: f64 = raw_amount
        .parse()
        .map_err(|_| format!("Invalid price number: '{raw_amount}'"))?;
    if !amount.is_finite() || amount < 0.0 {
        return Err("Price must be finite and non-negative".to_string());
    }
    let currency = slice
        .get(2)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or("Missing price currency")?;
    let frequency = slice
        .get(3)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // Check for conflicting legacy JSON price evidence in content.
    if legacy_json_price_conflicts(&event.content, amount, &currency) {
        return Err("Legacy JSON content price conflicts with signed price tag".to_string());
    }

    Ok(SignedPriceTag {
        amount,
        currency,
        frequency,
    })
}

fn is_non_negative_decimal(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let (whole, frac) = match s.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (s, None),
    };
    let whole_ok = whole == "0"
        || (!whole.is_empty()
            && !whole.starts_with('0')
            && whole.bytes().all(|b| b.is_ascii_digit()));
    let frac_ok = match frac {
        None => true,
        Some(f) => !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()),
    };
    whole_ok && frac_ok
}

fn legacy_json_price_conflicts(content: &str, tag_amount: f64, tag_currency: &str) -> bool {
    let trimmed = content.trim();
    if !trimmed.starts_with('{') {
        return false;
    }
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(trimmed)
    else {
        return false;
    };
    let tag_norm = normalize_currency_identity(tag_currency);
    let has_price = map.contains_key("price");
    let has_currency = map.contains_key("currency");
    if has_price || has_currency {
        let legacy_price = map.get("price").and_then(|v| v.as_f64());
        let legacy_currency = map.get("currency").and_then(|v| v.as_str());
        match (legacy_price, legacy_currency) {
            (Some(lp), Some(lc))
                if lp.is_finite()
                    && (lp - tag_amount).abs() <= 1e-9
                    && normalize_currency_identity(lc) == tag_norm => {}
            _ => return true,
        }
    }
    if let Some(ps) = map.get("priceSats") {
        match ps.as_u64() {
            Some(sats)
                if tag_norm == "SATS" && (sats as f64 - tag_amount).abs() <= 1e-6 => {}
            _ => return true,
        }
    }
    if let Some(src) = map.get("sourcePrice") {
        let Some(obj) = src.as_object() else {
            return true;
        };
        let amt = obj.get("amount").and_then(|v| v.as_f64());
        let cur = obj.get("currency").and_then(|v| v.as_str());
        let ncur = obj.get("normalizedCurrency").and_then(|v| v.as_str());
        match (amt, cur, ncur) {
            (Some(a), Some(c), Some(nc))
                if (a - tag_amount).abs() <= 1e-9
                    && normalize_currency_identity(c) == normalize_currency_identity(nc)
                    && normalize_currency_identity(c) == tag_norm => {}
            _ => return true,
        }
    }
    false
}

/// Preserved `["shipping_option", coordinate, extra_cost?]` reference on `kind 30402`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProductShippingOptionRef {
    pub coordinate: String,
    pub d_tag: Option<String>,
    pub extra_cost: Option<f64>,
    pub extra_cost_malformed: bool,
}

/// Parse every `shipping_option` tag on `kind 30402`, preserving optional element 2 `extra_cost`.
pub fn parse_product_shipping_option_refs(event: &Event) -> Vec<ProductShippingOptionRef> {
    let mut out = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) != Some("shipping_option") {
            continue;
        }
        let coordinate = slice.get(1).map(|s| s.trim()).unwrap_or("").to_string();
        let d_tag = coordinate
            .splitn(3, ':')
            .nth(2)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let has_extra = slice.len() == 3;
        let supported_shape = slice.len() == 2 || has_extra;
        let extra_cost = if has_extra {
            slice
                .get(2)
                .map(|s| s.trim())
                .filter(|s| is_non_negative_decimal(s))
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)
        } else {
            None
        };
        let extra_cost_malformed =
            coordinate.is_empty() || !supported_shape || (has_extra && extra_cost.is_none());
        out.push(ProductShippingOptionRef {
            coordinate,
            d_tag,
            extra_cost,
            extra_cost_malformed,
        });
    }
    out
}

/// Source money quote carried in per-product shipping adjustments.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcePriceQuote {
    pub amount: f64,
    pub currency: String,
    pub normalized_currency: String,
}

/// Per-product shipping adjustments carried via `["conduit_shipping_adjustments", "1", json]`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductShippingAdjustments {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight_allowance_grams: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handling: Option<SourcePriceQuote>,
}

/// Parse optional `["conduit_shipping_adjustments", "1", json]` tag from a `kind 30402` event.
pub fn parse_product_shipping_adjustments(
    event: &Event,
) -> Result<Option<ProductShippingAdjustments>, String> {
    let tags: Vec<&[String]> = event
        .tags
        .iter()
        .map(|t| t.as_slice())
        .filter(|s| s.first().map(String::as_str) == Some(WIRE_TAG_SHIPPING_ADJUSTMENTS))
        .collect();
    if tags.is_empty() {
        return Ok(None);
    }
    if tags.len() > 1 {
        return Err("Duplicate shipping adjustments tag".to_string());
    }
    let slice = tags[0];
    if slice.get(1).map(String::as_str) != Some("1") {
        return Err("Unsupported shipping adjustments version".to_string());
    }
    let json_str = slice.get(2).ok_or("Missing shipping adjustments payload")?;
    let parsed: ProductShippingAdjustments = serde_json::from_str(json_str)
        .map_err(|e| format!("Invalid shipping adjustments JSON: {e}"))?;
    if let Some(ref h) = parsed.handling
        && (!h.amount.is_finite()
            || h.amount < 0.0
            || normalize_currency_identity(&h.currency)
                != normalize_currency_identity(&h.normalized_currency))
    {
        return Err("Invalid shipping handling quote".to_string());
    }
    Ok(Some(parsed))
}

/// Normalize a `weight` tag `(value, unit)` into integer grams.
pub fn weight_to_grams(value: f64, unit: &str) -> Option<u64> {
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    let grams = match unit.trim().to_ascii_lowercase().as_str() {
        "g" | "gram" | "grams" => value,
        "kg" | "kilogram" | "kilograms" => value * 1_000.0,
        "oz" | "ounce" | "ounces" => value * 28.349_523_125,
        "lb" | "lbs" | "pound" | "pounds" => value * 453.592_37,
        _ => return None,
    };
    let rounded = grams.round();
    if !rounded.is_finite() || rounded < 1.0 || rounded > u64::MAX as f64 {
        return None;
    }
    Some(rounded as u64)
}

/// Normalize a `dim` tag `("LxWxH", unit)` into centimeters `(length, width, height)`.
pub fn parse_dimensions_cm(dims: &str, unit: &str) -> Option<(f64, f64, f64)> {
    let normalized = dims.trim().replace(['×', 'X'], "x");
    let parts: Vec<f64> = normalized
        .split('x')
        .map(|s| s.trim().parse::<f64>().ok())
        .collect::<Option<Vec<_>>>()?;
    if parts.len() != 3 || parts.iter().any(|&v| !v.is_finite() || v <= 0.0) {
        return None;
    }
    let scale = match unit.trim().to_ascii_lowercase().as_str() {
        "cm" | "centimeter" | "centimeters" => 1.0,
        "mm" | "millimeter" | "millimeters" => 0.1,
        "m" | "meter" | "meters" => 100.0,
        "in" | "inch" | "inches" => 2.54,
        "ft" | "foot" | "feet" => 30.48,
        _ => return None,
    };
    Some((parts[0] * scale, parts[1] * scale, parts[2] * scale))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nips::nip99_commerce::KIND_PRODUCT;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
    use nostr::key::Keys;

    #[test]
    fn test_listing_status_precedence() {
        // Explicit status wins over stock & visibility
        assert_eq!(
            resolve_listing_status(Some("sold"), Some("on-sale"), Some(5), false),
            ListingStatus::Sold
        );
        // Variable parent with stock == 0 is NOT OutOfStock
        assert_eq!(
            resolve_listing_status(None, Some("on-sale"), Some(0), true),
            ListingStatus::Active
        );
        // Simple item with stock == 0 IS OutOfStock
        assert_eq!(
            resolve_listing_status(None, Some("on-sale"), Some(0), false),
            ListingStatus::OutOfStock
        );
        // Hidden is Unlisted (excluded from browse, directly purchasable)
        let unlisted = resolve_listing_status(None, Some("hidden"), Some(3), false);
        assert_eq!(unlisted, ListingStatus::Unlisted);
        assert!(!unlisted.is_browse_visible());
        assert!(unlisted.is_purchasable());
        // Pre-order
        assert_eq!(
            resolve_listing_status(None, Some("pre-order"), Some(10), false),
            ListingStatus::PreOrder
        );
    }

    #[test]
    fn test_media_sort_order_imeta_and_url_validation() {
        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::Custom(KIND_PRODUCT), "desc")
            .tags([
                Tag::custom("image", vec!["javascript:alert(1)".to_string()]),
                Tag::custom(
                    "image",
                    vec![
                        "https://img.example.com/second.jpg".to_string(),
                        "800x600".to_string(),
                        "2".to_string(),
                    ],
                ),
                Tag::custom(
                    "image",
                    vec![
                        "https://img.example.com/first.jpg".to_string(),
                        "".to_string(),
                        "0".to_string(),
                    ],
                ),
                Tag::custom(
                    "imeta",
                    vec![
                        "url https://img.example.com/first.jpg".to_string(),
                        "alt Front view".to_string(),
                        "blurhash LKO2?U%2Tw=w]~RBVZRi".to_string(),
                        "dim 1200x1500".to_string(),
                    ],
                ),
            ])
            .finalize(&keys)
            .unwrap();
        let imgs = parse_product_media_tags(&ev);
        assert_eq!(imgs.len(), 2);
        assert_eq!(imgs[0].url, "https://img.example.com/first.jpg");
        assert_eq!(imgs[0].alt.as_deref(), Some("Front view"));
        assert_eq!(imgs[0].dimensions.as_deref(), Some("1200x1500"));
        assert_eq!(imgs[1].url, "https://img.example.com/second.jpg");
    }

    #[test]
    fn test_strict_price_and_shipping_extra_cost() {
        let keys = Keys::generate();
        let conflict = EventBuilder::new(
            Kind::Custom(KIND_PRODUCT),
            r#"{"price": 99, "currency": "USD"}"#,
        )
        .tags([Tag::custom("price", vec!["25".to_string(), "USD".to_string()])])
        .finalize(&keys)
        .unwrap();
        assert!(parse_signed_product_price_strict(&conflict).is_err());

        let valid = EventBuilder::new(Kind::Custom(KIND_PRODUCT), "Handcrafted mug")
            .tags([
                Tag::custom("price", vec!["25.50".to_string(), "USD".to_string()]),
                Tag::custom(
                    "shipping_option",
                    vec![
                        format!("30406:{}:usps", keys.public_key().to_hex()),
                        "3.50".to_string(),
                    ],
                ),
            ])
            .finalize(&keys)
            .unwrap();
        let price = parse_signed_product_price_strict(&valid).unwrap();
        assert_eq!(price.amount, 25.5);
        let refs = parse_product_shipping_option_refs(&valid);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].extra_cost, Some(3.5));
        assert!(!refs[0].extra_cost_malformed);
    }

    #[test]
    fn test_weight_and_dimension_normalization() {
        assert_eq!(weight_to_grams(1.5, "kg"), Some(1500));
        assert_eq!(weight_to_grams(16.0, "oz"), Some(454));
        assert_eq!(weight_to_grams(2.0, "lb"), Some(907));
        let (l, w, h) = parse_dimensions_cm("10x20x30", "cm").unwrap();
        assert!((l - 10.0).abs() < 1e-6 && (w - 20.0).abs() < 1e-6 && (h - 30.0).abs() < 1e-6);
    }
}
