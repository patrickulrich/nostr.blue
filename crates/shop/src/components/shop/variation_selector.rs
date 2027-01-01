//! Interactive Product Variation Selector (`ProductVariationSelector`).
//!
//! Renders structured variation axes across sibling NIP-99 Kind-30402 products
//! using `resolve_purchasable_selection` and `is_axis_option_available` so
//! unavailable combinations dim cleanly while still letting buyers inspect them.

use crate::utils::nip99::Product;
use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::{
    compute_variation_axes, extract_variation_attributes, is_axis_option_available,
    resolve_purchasable_selection, FamilySelectionResult, FamilyVariantCandidate,
};
use std::collections::BTreeMap;

#[component]
pub fn ProductVariationSelector(
    current: Product,
    variants: Vec<Product>,
    on_select_variant: EventHandler<Product>,
) -> Element {
    if variants.len() <= 1 {
        return rsx! {};
    }

    let variant_attrs: Vec<(Product, BTreeMap<String, String>)> = variants
        .into_iter()
        .map(|v| {
            let specs: Vec<(String, String)> = v
                .specs
                .iter()
                .map(|s| (s.key.clone(), s.value.clone()))
                .collect();
            let attrs = extract_variation_attributes(&specs);
            (v, attrs)
        })
        .collect();

    let candidates: Vec<FamilyVariantCandidate> = variant_attrs
        .iter()
        .map(|(v, attrs)| FamilyVariantCandidate {
            coordinate: v.coordinate.clone(),
            pubkey: v.pubkey.clone(),
            attributes: attrs.clone(),
            stock: v.stock,
            purchasable: v.is_purchasable(),
            price_amount: v.price.amount,
            price_currency: v.price.currency.clone(),
            has_own_images: !v.images.is_empty(),
        })
        .collect();

    let current_specs: Vec<(String, String)> = current
        .specs
        .iter()
        .map(|s| (s.key.clone(), s.value.clone()))
        .collect();
    let current_attrs = extract_variation_attributes(&current_specs);

    let all_attr_maps: Vec<BTreeMap<String, String>> =
        variant_attrs.iter().map(|(_, a)| a.clone()).collect();
    let axes = compute_variation_axes(&all_attr_maps);

    if axes.is_empty() {
        return rsx! {
            div { class: "space-y-2",
                span { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                    "Options ({variant_attrs.len()})"
                }
                div { class: "flex flex-wrap gap-2",
                    for (variant, _) in variant_attrs.iter() {
                        {
                            let v = variant.clone();
                            let selected = v.coordinate == current.coordinate;
                            let unavailable = !v.is_purchasable();
                            let cls = if selected {
                                "px-3 py-1.5 rounded-xl text-xs font-semibold border-2 border-primary bg-primary/10 text-primary transition cursor-pointer"
                            } else if unavailable {
                                "px-3 py-1.5 rounded-xl text-xs font-medium border border-border/60 bg-muted/35 text-muted-foreground/70 line-through transition cursor-pointer"
                            } else {
                                "px-3 py-1.5 rounded-xl text-xs font-medium border border-border bg-card hover:border-primary/50 text-foreground transition cursor-pointer"
                            };
                            rsx! {
                                button {
                                    key: "{v.coordinate}",
                                    r#type: "button",
                                    class: "{cls}",
                                    onclick: move |_| on_select_variant.call(v.clone()),
                                    "{variant.title}"
                                }
                            }
                        }
                    }
                }
            }
        };
    }

    rsx! {
        div { class: "space-y-3.5",
            for axis in axes.iter() {
                {
                    let axis_name = axis.name.clone();
                    let active_val = current_attrs.get(&axis_name).cloned();
                    rsx! {
                        div { key: "axis-{axis_name}", class: "space-y-2",
                            div { class: "flex items-center justify-between text-xs",
                                span { class: "font-semibold uppercase tracking-wider text-muted-foreground",
                                    "{axis_name}"
                                }
                                if let Some(ref val) = active_val {
                                    span { class: "font-medium text-foreground", "{val}" }
                                }
                            }
                            div { class: "flex flex-wrap gap-2",
                                for val in axis.values.iter() {
                                    {
                                        let is_selected = active_val.as_deref() == Some(val.as_str());
                                        let available = is_axis_option_available(
                                            &candidates,
                                            &current_attrs,
                                            &axis_name,
                                            val,
                                        );
                                        let mut desired = current_attrs.clone();
                                        desired.insert(axis_name.clone(), val.clone());

                                        let resolved_coord = match resolve_purchasable_selection(
                                            &current.pubkey,
                                            &candidates,
                                            &axes,
                                            &desired,
                                        ) {
                                            FamilySelectionResult::Selected { coordinate, .. } => Some(coordinate),
                                            FamilySelectionResult::SelectionRequired { compatible_coordinates } => {
                                                compatible_coordinates.into_iter().next()
                                            }
                                            FamilySelectionResult::Unavailable(_) => None,
                                        };
                                        let resolved_product = resolved_coord
                                            .and_then(|c| {
                                                let norm_c = crate::stores::shop_store::normalize_shop_coord(&c);
                                                variant_attrs.iter().find(|(p, _)| {
                                                    crate::stores::shop_store::normalize_shop_coord(&p.coordinate)
                                                        == norm_c
                                                })
                                            })
                                            .or_else(|| variant_attrs.iter().find(|(_, a)| *a == desired))
                                            .or_else(|| {
                                                variant_attrs.iter().find(|(_, a)| {
                                                    a.get(&axis_name).map(String::as_str) == Some(val.as_str())
                                                })
                                            })
                                            .map(|(p, _)| p.clone());

                                        let cls = if is_selected {
                                            "px-3.5 py-1.5 rounded-xl text-xs font-semibold border-2 border-primary bg-primary/10 text-primary transition cursor-pointer"
                                        } else if !available {
                                            "px-3.5 py-1.5 rounded-xl text-xs font-medium border border-border/60 bg-muted/35 text-muted-foreground/65 line-through hover:border-border transition cursor-pointer"
                                        } else {
                                            "px-3.5 py-1.5 rounded-xl text-xs font-medium border border-border bg-card hover:border-primary/50 text-foreground transition cursor-pointer"
                                        };
                                        rsx! {
                                            button {
                                                key: "{axis_name}-{val}",
                                                r#type: "button",
                                                class: "{cls}",
                                                disabled: resolved_product.is_none(),
                                                onclick: move |_| {
                                                    if let Some(ref next_p) = resolved_product {
                                                        on_select_variant.call(next_p.clone());
                                                    }
                                                },
                                                "{val}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
