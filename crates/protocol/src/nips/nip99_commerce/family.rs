//! Product family grouping, multi-axis variation resolution, image projection,
//! and minimum-price summaries.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Spec keys commonly used to denote product variations across NIP-99 clients.
const VARIATION_AXIS_KEYS: &[&str] = &[
    "size",
    "color",
    "colour",
    "material",
    "edition",
    "style",
    "flavor",
    "flavour",
    "capacity",
    "storage",
    "finish",
    "variant",
    "option",
    "pack",
    "model",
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

/// Extract variation key-value attributes (e.g. `Size -> Large`, `Color -> Black`)
/// from a product's `spec` pairs.
pub fn extract_variation_attributes(specs: &[(String, String)]) -> BTreeMap<String, String> {
    let mut attrs = BTreeMap::new();
    for (k, v) in specs {
        let key_clean = k.trim();
        let val_clean = v.trim();
        if key_clean.is_empty() || val_clean.is_empty() {
            continue;
        }
        let lower = key_clean.to_ascii_lowercase();
        if lower == "family" || lower == "product_family" || lower == "sku" {
            continue;
        }
        if let Some(stripped) = lower.strip_prefix("variation:") {
            let label = title_case_axis(stripped);
            attrs.insert(label, val_clean.to_string());
        } else if VARIATION_AXIS_KEYS.contains(&lower.as_str()) {
            attrs.insert(title_case_axis(&lower), val_clean.to_string());
        }
    }
    attrs
}

fn title_case_axis(raw: &str) -> String {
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

/// Choose the representative lowest-priced child index for `"From $X"` display,
/// preferring purchasable in-stock variants when any exist.
pub fn pick_family_min_price_index(children: &[FamilyVariantCandidate]) -> Option<usize> {
    if children.is_empty() {
        return None;
    }
    let has_in_stock = children
        .iter()
        .any(|c| c.purchasable && c.stock != Some(0));
    children
        .iter()
        .enumerate()
        .filter(|(_, c)| !has_in_stock || (c.purchasable && c.stock != Some(0)))
        .min_by(|(_, a), (_, b)| {
            a.price_amount
                .partial_cmp(&b.price_amount)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(idx, _)| idx)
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
}
