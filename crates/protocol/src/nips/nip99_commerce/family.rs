//! Product family grouping, multi-axis variation resolution, image projection,
//! and minimum-price summaries.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::{
    convert_shipping_minor_exact, currency_fraction_digits, is_valid_currency_code,
    normalize_currency_identity, ShippingPricingRates,
};

/// Reserved / non-axis metadata `spec` keys excluded from shopper-selectable
/// variation axes (e.g. family grouping keys and catalog identifier codes).
const NON_AXIS_SPEC_KEYS: &[&str] = &[
    "family",
    "product_family",
    "sku",
    "upc",
    "ean",
    "gtin",
    "isbn",
    "mpn",
    "barcode",
];

/// Extract the family key for a product if it participates in a multi-variation family.
///
/// Resolution order:
/// 1. Explicit `parent_product` coordinate (`a` tag referencing `30402:<merchant>:<parent-d>`)
///    when authored by the **same merchant** (case-normalized).
/// 2. Explicit `spec` tag with key `"family"` or `"product_family"` (scoped to merchant).
/// 3. For `variation` / `variable` products without an explicit parent, its own coordinate.
pub fn resolve_family_key(
    merchant_pubkey: &str,
    coordinate: &str,
    parent_product: Option<&str>,
    specs: &[(String, String)],
    is_variable_or_variation: bool,
) -> Option<String> {
    let merchant_lower = merchant_pubkey.trim().to_ascii_lowercase();
    if let Some(parent) = parent_product
        && let Some((30402, pk, d)) = super::parse_coord_parts(parent)
        && pk == merchant_lower
    {
        return Some(format!("30402:{pk}:{d}"));
    }
    for (k, v) in specs {
        let kl = k.trim().to_ascii_lowercase();
        let vt = v.trim();
        if (kl == "family" || kl == "product_family") && !vt.is_empty() {
            return Some(format!("family:{merchant_lower}:{}", vt.to_ascii_lowercase()));
        }
    }
    if is_variable_or_variation {
        return super::normalize_coordinate(coordinate).or_else(|| Some(coordinate.to_string()));
    }
    None
}

/// Extract variation key-value attributes (e.g. `Size -> Large`, `Roast -> Dark`)
/// from a product's `spec` pairs.
///
/// Accepts any valid non-reserved `spec` key (not limited to a fixed allowlist),
/// strips an optional `variation:` prefix, and excludes non-axis metadata keys
/// such as `sku`, `family`, `product_family`, and barcode/catalog identifiers.
pub fn extract_variation_attributes(specs: &[(String, String)]) -> BTreeMap<String, String> {
    let mut attrs = BTreeMap::new();
    for (k, v) in specs {
        let key_clean = k.trim();
        let val_clean = v.trim();
        if key_clean.is_empty()
            || val_clean.is_empty()
            || key_clean.chars().any(|c| c.is_control())
            || val_clean.chars().any(|c| c.is_control())
        {
            continue;
        }
        let lower = key_clean.to_ascii_lowercase();
        let axis_raw = lower
            .strip_prefix("variation:")
            .map(str::trim)
            .unwrap_or(lower.as_str());
        if axis_raw.is_empty() || NON_AXIS_SPEC_KEYS.contains(&axis_raw) {
            continue;
        }
        let label = format_axis_label(axis_raw);
        if !label.is_empty() {
            attrs.insert(label, val_clean.to_string());
        }
    }
    attrs
}

fn format_axis_label(raw: &str) -> String {
    raw.split(['_', '-'])
        .flat_map(|part| part.split_whitespace())
        .filter(|w| !w.is_empty())
        .map(title_case_word)
        .collect::<Vec<_>>()
        .join(" ")
}

fn title_case_word(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut chars = trimmed.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

/// A single variation axis (e.g. `Size` with values `["S", "M", "L"]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VariationAxis {
    pub name: String,
    pub values: Vec<String>,
}

/// Build the ordered list of variation axes across a family's member attribute maps.
pub fn compute_variation_axes(members: &[BTreeMap<String, String>]) -> Vec<VariationAxis> {
    let mut by_axis: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for member in members {
        for (k, v) in member {
            let entry = by_axis.entry(k.clone()).or_default();
            if !entry.contains(v) {
                entry.push(v.clone());
            }
        }
    }
    by_axis
        .into_iter()
        .filter(|(_, vals)| !vals.is_empty())
        .map(|(name, values)| VariationAxis { name, values })
        .collect()
}

/// Minimal pure descriptor for one variation candidate inside a family.
#[derive(Clone, Debug, PartialEq)]
pub struct FamilyVariantCandidate {
    pub coordinate: String,
    pub pubkey: String,
    pub attributes: BTreeMap<String, String>,
    pub stock: Option<u32>,
    pub purchasable: bool,
    pub price_amount: f64,
    pub price_currency: String,
    pub has_own_images: bool,
}

/// Reason a requested variation selection cannot be added to cart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FamilyUnavailableReason {
    SoldOut,
    NoMatch,
    FamilyUnavailable,
    InvalidSelection,
}

/// Result of resolving a partial or complete variation axis selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FamilySelectionResult {
    Selected {
        coordinate: String,
        use_parent_images: bool,
    },
    SelectionRequired {
        compatible_coordinates: Vec<String>,
    },
    Unavailable(FamilyUnavailableReason),
}

/// Resolve a user's selected axis map against a family's children (same-merchant only).
pub fn resolve_purchasable_selection(
    parent_pubkey: &str,
    children: &[FamilyVariantCandidate],
    axes: &[VariationAxis],
    selected: &BTreeMap<String, String>,
) -> FamilySelectionResult {
    let parent_pk = parent_pubkey.trim().to_ascii_lowercase();
    let valid_children: Vec<&FamilyVariantCandidate> = children
        .iter()
        .filter(|c| c.pubkey.trim().eq_ignore_ascii_case(&parent_pk))
        .collect();
    if valid_children.is_empty() {
        return FamilySelectionResult::Unavailable(FamilyUnavailableReason::FamilyUnavailable);
    }

    let known_axes: Vec<String> = axes
        .iter()
        .map(|a| a.name.trim().to_ascii_lowercase())
        .collect();
    for k in selected.keys() {
        if !known_axes.contains(&k.trim().to_ascii_lowercase()) {
            return FamilySelectionResult::Unavailable(FamilyUnavailableReason::InvalidSelection);
        }
    }

    let compatible: Vec<&FamilyVariantCandidate> = valid_children
        .into_iter()
        .filter(|child| {
            selected.iter().all(|(sel_k, sel_v)| {
                child.attributes.iter().any(|(ck, cv)| {
                    ck.trim().eq_ignore_ascii_case(sel_k.trim())
                        && cv.trim().eq_ignore_ascii_case(sel_v.trim())
                })
            })
        })
        .collect();

    if compatible.is_empty() {
        return FamilySelectionResult::Unavailable(FamilyUnavailableReason::NoMatch);
    }
    if selected.len() < axes.len() {
        return FamilySelectionResult::SelectionRequired {
            compatible_coordinates: compatible.into_iter().map(|c| c.coordinate.clone()).collect(),
        };
    }
    if compatible.len() != 1 {
        return FamilySelectionResult::Unavailable(FamilyUnavailableReason::InvalidSelection);
    }
    let chosen = compatible[0];
    if !chosen.purchasable || chosen.stock == Some(0) {
        return FamilySelectionResult::Unavailable(FamilyUnavailableReason::SoldOut);
    }
    FamilySelectionResult::Selected {
        coordinate: chosen.coordinate.clone(),
        use_parent_images: !chosen.has_own_images,
    }
}

/// Check whether selecting `(axis_name, axis_value)` given the other currently selected axes
/// leads to at least one in-stock / purchasable variation (drives swatch dimming in UI).
pub fn is_axis_option_available(
    children: &[FamilyVariantCandidate],
    current_selection: &BTreeMap<String, String>,
    axis_name: &str,
    axis_value: &str,
) -> bool {
    children.iter().any(|child| {
        if !child.purchasable || child.stock == Some(0) {
            return false;
        }
        let matches_candidate = child.attributes.iter().any(|(k, v)| {
            k.trim().eq_ignore_ascii_case(axis_name.trim())
                && v.trim().eq_ignore_ascii_case(axis_value.trim())
        });
        if !matches_candidate {
            return false;
        }
        current_selection.iter().all(|(sel_k, sel_v)| {
            if sel_k.trim().eq_ignore_ascii_case(axis_name.trim()) {
                return true;
            }
            child.attributes.iter().any(|(ck, cv)| {
                ck.trim().eq_ignore_ascii_case(sel_k.trim())
                    && cv.trim().eq_ignore_ascii_case(sel_v.trim())
            })
        })
    })
}

/// Normalize a candidate price into `(canonical_currency_group, comparable_minor_units)`.
///
/// Exact same-asset denominations share a group so e.g. `0.001 BTC` (`100_000_000 msats`)
/// compares accurately against `50_000 SATS` (`50_000_000 msats`), while distinct
/// unconvertible currencies (`USD` vs `SATS`, `USD` vs `EUR`) remain in separate groups.
fn comparable_price_key(amount: f64, currency: &str) -> Option<(String, u128)> {
    if !amount.is_finite() || amount < 0.0 || !is_valid_currency_code(currency) {
        return None;
    }
    let norm = normalize_currency_identity(currency);
    match norm.as_str() {
        "BTC" => {
            let msats = (amount * 100_000_000_000.0).round();
            (msats.is_finite() && msats >= 0.0 && msats <= u128::MAX as f64)
                .then_some(("BTC_UNIT".to_string(), msats as u128))
        }
        "SATS" => {
            let msats = (amount * 1_000.0).round();
            (msats.is_finite() && msats >= 0.0 && msats <= u128::MAX as f64)
                .then_some(("BTC_UNIT".to_string(), msats as u128))
        }
        "MSATS" => {
            let msats = amount.round();
            (msats.is_finite() && msats >= 0.0 && msats <= u128::MAX as f64)
                .then_some(("BTC_UNIT".to_string(), msats as u128))
        }
        "BCH" => {
            let bch_sats = (amount * 100_000_000.0).round();
            (bch_sats.is_finite() && bch_sats >= 0.0 && bch_sats <= u128::MAX as f64)
                .then_some(("BCH_UNIT".to_string(), bch_sats as u128))
        }
        "BCH-SAT" => {
            let bch_sats = amount.round();
            (bch_sats.is_finite() && bch_sats >= 0.0 && bch_sats <= u128::MAX as f64)
                .then_some(("BCH_UNIT".to_string(), bch_sats as u128))
        }
        "XSL" => {
            let grains = (amount * 100_000_000.0).round();
            (grains.is_finite() && grains >= 0.0 && grains <= u128::MAX as f64)
                .then_some(("XSL_UNIT".to_string(), grains as u128))
        }
        "GRAINS" => {
            let grains = amount.round();
            (grains.is_finite() && grains >= 0.0 && grains <= u128::MAX as f64)
                .then_some(("XSL_UNIT".to_string(), grains as u128))
        }
        other => {
            let scale = 10_f64.powi(currency_fraction_digits(other) as i32);
            let minor = (amount * scale).round();
            (minor.is_finite() && minor >= 0.0 && minor <= u128::MAX as f64)
                .then_some((other.to_string(), minor as u128))
        }
    }
}

/// Choose the representative lowest-priced child index for `"From $X"` display,
/// preferring purchasable in-stock variants when any exist.
///
/// Safety invariants:
/// - Ignores candidates with `NaN`, `Infinity`, negative prices, or malformed currency codes.
/// - Compares exact unit-converted minor units within the same asset family (`BTC`/`SATS`,
///   `BCH`/`BCH-SAT`, `XSL`/`GRAINS`) or same ISO fiat currency.
/// - Returns `None` when eligible candidates span incompatible currencies (e.g. `1 USD` vs
///   `1000 SATS`) instead of comparing raw floats across currencies; use
///   [`pick_family_min_price_index_with_rates`] or [`pick_family_min_price_index_by_currency`]
///   for mixed-currency families.
pub fn pick_family_min_price_index(children: &[FamilyVariantCandidate]) -> Option<usize> {
    let valid: Vec<(usize, &FamilyVariantCandidate, String, u128)> = children
        .iter()
        .enumerate()
        .filter_map(|(idx, c)| {
            let (group, minor) = comparable_price_key(c.price_amount, &c.price_currency)?;
            Some((idx, c, group, minor))
        })
        .collect();
    if valid.is_empty() {
        return None;
    }
    let has_in_stock = valid
        .iter()
        .any(|(_, c, _, _)| c.purchasable && c.stock != Some(0));
    let eligible: Vec<&(usize, &FamilyVariantCandidate, String, u128)> = valid
        .iter()
        .filter(|(_, c, _, _)| !has_in_stock || (c.purchasable && c.stock != Some(0)))
        .collect();
    let first_group = &eligible.first()?.2;
    if eligible.iter().any(|(_, _, g, _)| g != first_group) {
        // Mixed incompatible currencies — refuse nonsensical raw float comparison.
        return None;
    }
    eligible
        .into_iter()
        .min_by_key(|(_, _, _, minor)| *minor)
        .map(|(idx, _, _, _)| *idx)
}

/// Group eligible family candidates by canonical currency group and return the
/// lowest-priced candidate index for each group.
pub fn pick_family_min_price_index_by_currency(
    children: &[FamilyVariantCandidate],
) -> BTreeMap<String, usize> {
    let valid: Vec<(usize, &FamilyVariantCandidate, String, u128)> = children
        .iter()
        .enumerate()
        .filter_map(|(idx, c)| {
            let (group, minor) = comparable_price_key(c.price_amount, &c.price_currency)?;
            Some((idx, c, group, minor))
        })
        .collect();
    let has_in_stock = valid
        .iter()
        .any(|(_, c, _, _)| c.purchasable && c.stock != Some(0));
    let mut best: BTreeMap<String, (usize, u128)> = BTreeMap::new();
    for (idx, c, group, minor) in valid {
        if has_in_stock && (!c.purchasable || c.stock == Some(0)) {
            continue;
        }
        best.entry(group)
            .and_modify(|entry| {
                if minor < entry.1 {
                    *entry = (idx, minor);
                }
            })
            .or_insert((idx, minor));
    }
    best.into_iter().map(|(k, (idx, _))| (k, idx)).collect()
}

/// Choose the lowest-priced child index across a possibly mixed-currency family
/// using exact rational FX conversion (`rates`) into satoshis. Falls back to
/// [`pick_family_min_price_index`] for single-currency families and returns `None`
/// if any eligible variant cannot be converted with the supplied `rates`.
pub fn pick_family_min_price_index_with_rates(
    children: &[FamilyVariantCandidate],
    rates: &ShippingPricingRates,
) -> Option<usize> {
    if let Some(same_cur) = pick_family_min_price_index(children) {
        return Some(same_cur);
    }
    let valid: Vec<(usize, &FamilyVariantCandidate)> = children
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            c.price_amount.is_finite()
                && c.price_amount >= 0.0
                && is_valid_currency_code(&c.price_currency)
        })
        .collect();
    if valid.is_empty() {
        return None;
    }
    let has_in_stock = valid
        .iter()
        .any(|(_, c)| c.purchasable && c.stock != Some(0));
    let mut best: Option<(usize, u64)> = None;
    for (idx, c) in valid {
        if has_in_stock && (!c.purchasable || c.stock == Some(0)) {
            continue;
        }
        let minor = super::money_to_minor_units(c.price_amount, &c.price_currency)?;
        let sats = convert_shipping_minor_exact(minor, &c.price_currency, "SATS", rates).ok()?;
        if best.is_none_or(|(_, prev)| sats < prev) {
            best = Some((idx, sats));
        }
    }
    best.map(|(idx, _)| idx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_product_family_and_axes() {
        let merchant = "a".repeat(64);
        let parent = format!("30402:{merchant}:tee");
        let k1 = resolve_family_key(
            &merchant,
            &format!("30402:{merchant}:tee-s-blk"),
            Some(&parent),
            &[("size".into(), "S".into()), ("color".into(), "Black".into())],
            true,
        );
        assert_eq!(k1.as_deref(), Some(parent.as_str()));

        // Cross-author parent must NOT group into another merchant's family
        let foreign_parent = format!("30402:{}:tee", "b".repeat(64));
        let k_foreign = resolve_family_key(
            &merchant,
            &format!("30402:{merchant}:spoof"),
            Some(&foreign_parent),
            &[],
            false,
        );
        assert!(k_foreign.is_none());

        let attrs1 = extract_variation_attributes(&[
            ("size".into(), "S".into()),
            ("color".into(), "Black".into()),
            ("sku".into(), "TEE-S-BLK".into()),
        ]);
        let attrs2 = extract_variation_attributes(&[
            ("size".into(), "L".into()),
            ("color".into(), "Sand".into()),
        ]);
        let axes = compute_variation_axes(&[attrs1.clone(), attrs2.clone()]);
        assert_eq!(axes.len(), 2);
        assert_eq!(axes[0].name, "Color");
        assert_eq!(axes[0].values, vec!["Black", "Sand"]);
        assert_eq!(axes[1].name, "Size");
        assert_eq!(axes[1].values, vec!["S", "L"]);

        let children = vec![
            FamilyVariantCandidate {
                coordinate: format!("30402:{merchant}:tee-s-blk"),
                pubkey: merchant.clone(),
                attributes: attrs1,
                stock: Some(0),
                purchasable: true,
                price_amount: 20.0,
                price_currency: "USD".into(),
                has_own_images: false,
            },
            FamilyVariantCandidate {
                coordinate: format!("30402:{merchant}:tee-l-snd"),
                pubkey: merchant.clone(),
                attributes: attrs2,
                stock: Some(4),
                purchasable: true,
                price_amount: 25.0,
                price_currency: "USD".into(),
                has_own_images: true,
            },
        ];
        // Min price prefers in-stock variant (index 1, $25) over sold-out variant ($20)
        assert_eq!(pick_family_min_price_index(&children), Some(1));

        let mut sel = BTreeMap::new();
        sel.insert("Color".into(), "Black".into());
        sel.insert("Size".into(), "S".into());
        assert_eq!(
            resolve_purchasable_selection(&merchant, &children, &axes, &sel),
            FamilySelectionResult::Unavailable(FamilyUnavailableReason::SoldOut)
        );
        assert!(!is_axis_option_available(&children, &BTreeMap::new(), "Color", "Black"));
        assert!(is_axis_option_available(&children, &BTreeMap::new(), "Color", "Sand"));
    }

    #[test]
    fn test_custom_spec_axes_accepted_and_sku_excluded() {
        let attrs = extract_variation_attributes(&[
            ("roast".into(), "Dark".into()),
            ("grind_type".into(), "Espresso".into()),
            ("variation:voltage".into(), "220V".into()),
            ("sku".into(), "COF-DK-ESP".into()),
            ("variation:sku".into(), "IGNORED".into()),
            ("upc".into(), "012345678905".into()),
            ("family".into(), "house-blend".into()),
        ]);
        assert_eq!(attrs.get("Roast").map(String::as_str), Some("Dark"));
        assert_eq!(attrs.get("Grind Type").map(String::as_str), Some("Espresso"));
        assert_eq!(attrs.get("Voltage").map(String::as_str), Some("220V"));
        assert!(!attrs.contains_key("Sku"));
        assert!(!attrs.contains_key("Upc"));
        assert!(!attrs.contains_key("Family"));
    }

    #[test]
    fn test_pick_family_min_price_rejects_mixed_currencies_and_converts_btc_units() {
        let merchant = "a".repeat(64);
        let mk = |d: &str, amount: f64, currency: &str| FamilyVariantCandidate {
            coordinate: format!("30402:{merchant}:{d}"),
            pubkey: merchant.clone(),
            attributes: BTreeMap::new(),
            stock: Some(5),
            purchasable: true,
            price_amount: amount,
            price_currency: currency.into(),
            has_own_images: true,
        };

        // 0.001 BTC = 100,000 sats > 50,000 SATS (index 1 MUST win, NOT 0.001 < 50000!)
        let btc_and_sats = vec![mk("btc", 0.001, "BTC"), mk("sats", 50_000.0, "SATS")];
        assert_eq!(pick_family_min_price_index(&btc_and_sats), Some(1));

        // Mixed incompatible currencies (1 USD vs 1000 SATS) must NOT compare raw floats
        let mixed = vec![mk("usd", 25.0, "USD"), mk("sats", 1_000.0, "SATS")];
        assert_eq!(pick_family_min_price_index(&mixed), None);
        let by_cur = pick_family_min_price_index_by_currency(&mixed);
        assert_eq!(by_cur.get("USD"), Some(&0));
        assert_eq!(by_cur.get("BTC_UNIT"), Some(&1));

        // With FX rates ($100,000/BTC -> 1,000 sats = $1 < $25), index 1 wins
        let rates = ShippingPricingRates {
            btc_usd: Some(100_000.0),
            bch_usd: None,
            fiat_usd_rates: BTreeMap::new(),
        };
        assert_eq!(pick_family_min_price_index_with_rates(&mixed, &rates), Some(1));

        // NaN / negative / Infinity candidates are ignored
        let with_bad = vec![
            mk("nan", f64::NAN, "USD"),
            mk("neg", -10.0, "USD"),
            mk("inf", f64::INFINITY, "USD"),
            mk("ok", 19.99, "USD"),
        ];
        assert_eq!(pick_family_min_price_index(&with_bad), Some(3));
    }
}
