//! Interactive Product Variation Selector (`ProductVariationSelector`).
//!
//! Renders structured variation axes (e.g., `Size: S | M | L`, `Color: Black | Sand`)
//! across sibling NIP-99 Kind-30402 products in a Product Family. Selecting a
//! value picks the matching variant (or closest in-stock sibling on that axis)
//! and calls `on_select_variant(variant.naddr)`.

use crate::utils::nip99::Product;
use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::{compute_variation_axes, extract_variation_attributes};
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

    let current_specs: Vec<(String, String)> = current
        .specs
        .iter()
        .map(|s| (s.key.clone(), s.value.clone()))
        .collect();
    let current_attrs = extract_variation_attributes(&current_specs);

    let all_attr_maps: Vec<BTreeMap<String, String>> =
        variant_attrs.iter().map(|(_, a)| a.clone()).collect();
    let axes = compute_variation_axes(&all_attr_maps);

    // Fallback: if siblings exist via parent_product but lack standard variation spec tags,
    // render clean title/price option pills directly.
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
                            let sold_out = !v.is_in_stock() || v.is_sold();
                            let cls = if selected {
                                "px-3 py-1.5 rounded-xl text-xs font-semibold border-2 border-primary bg-primary/10 text-primary transition cursor-pointer"
                            } else if sold_out {
                                "px-3 py-1.5 rounded-xl text-xs font-medium border border-border/70 bg-muted/40 text-muted-foreground line-through transition cursor-pointer"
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
                                        // Find best matching variant when selecting `(axis_name = val)`:
                                        // prefer exact match on all other current axes, else any variant with `axis_name = val`.
                                        let mut desired = current_attrs.clone();
                                        desired.insert(axis_name.clone(), val.clone());

                                        let exact_match = variant_attrs.iter().find(|(_, a)| *a == desired);
                                        let fallback_match = variant_attrs
                                            .iter()
                                            .find(|(_, a)| a.get(&axis_name).map(String::as_str) == Some(val.as_str()));
                                        let candidate = exact_match.or(fallback_match).map(|(p, _)| p.clone());
                                        let out_of_stock = candidate
                                            .as_ref()
                                            .map(|p| !p.is_in_stock() || p.is_sold())
                                            .unwrap_or(true);
                                        let cls = if is_selected {
                                            "px-3.5 py-1.5 rounded-xl text-xs font-semibold border-2 border-primary bg-primary/10 text-primary transition cursor-pointer"
                                        } else if out_of_stock {
                                            "px-3.5 py-1.5 rounded-xl text-xs font-medium border border-border/60 bg-muted/35 text-muted-foreground/75 line-through hover:border-border transition cursor-pointer"
                                        } else {
                                            "px-3.5 py-1.5 rounded-xl text-xs font-medium border border-border bg-card hover:border-primary/50 text-foreground transition cursor-pointer"
                                        };
                                        rsx! {
                                            button {
                                                key: "{axis_name}-{val}",
                                                r#type: "button",
                                                class: "{cls}",
                                                disabled: candidate.is_none(),
                                                onclick: move |_| {
                                                    if let Some(ref next_p) = candidate {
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
