//! CartSummary component - displays cart totals (separating Bitcoin sats, Scruple grains, and Bitcoin Cash sats)
use crate::utils::format::format_sats_with_separator;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr_plural;
use nostrblue_protocol::bch_tips::format_bch_auto;
use nostrblue_protocol::scruple_tips::format_scruple_auto;

#[derive(Props, Clone, PartialEq)]
pub struct CartSummaryProps {
    pub total_sats: u64,
    #[props(default = 0)]
    pub total_grains: u64,
    #[props(default = 0)]
    pub total_bch_sats: u64,
    #[props(default = 0)]
    pub shipping_sats: u64,
    #[props(default = 0)]
    pub item_count: usize,
}
/// Cart summary with totals
#[component]
pub fn CartSummary(props: CartSummaryProps) -> Element {
    let subtotal_formatted = format_sats_with_separator(props.total_sats);
    let shipping_formatted = format_sats_with_separator(props.shipping_sats);
    let grand_total = props.total_sats + props.shipping_sats;
    let grand_total_formatted = format_sats_with_separator(grand_total);
    let show_sats = grand_total > 0 || (props.total_grains == 0 && props.total_bch_sats == 0);
    let show_scruple = props.total_grains > 0;
    let show_bch = props.total_bch_sats > 0;
    let multi_asset = (show_sats as u8 + show_scruple as u8 + show_bch as u8) > 1;
    rsx! {
        div { class: "bg-card border border-border rounded-lg p-4 space-y-3",
            h3 { class: "font-semibold text-lg mb-3", "Order Summary" }
            if show_sats {
                div { class: "flex justify-between text-sm",
                    span { class: "text-muted-foreground",
                        {
                            if multi_asset {
                                "Bitcoin Subtotal".to_string()
                            } else {
                                let count = props.item_count;
                                let items_text = tr_plural(
                                    "marketplace.items",
                                    count as u64,
                                    &[("count", &count.to_string())],
                                );
                                format!("Subtotal ({items_text})")
                            }
                        }
                    }
                    span { "⚡{subtotal_formatted} sats" }
                }
            }
            if show_scruple {
                div { class: "flex justify-between text-sm",
                    span { class: "text-muted-foreground",
                        if multi_asset {
                            "Scruple Subtotal"
                        } else {
                            "Subtotal"
                        }
                    }
                    span { class: "text-teal-500 font-medium",
                        "{format_scruple_auto(props.total_grains)}"
                    }
                }
            }
            if show_bch {
                div { class: "flex justify-between text-sm",
                    span { class: "text-muted-foreground",
                        if multi_asset {
                            "Bitcoin Cash Subtotal"
                        } else {
                            "Subtotal"
                        }
                    }
                    span { class: "text-emerald-600 dark:text-emerald-400 font-medium",
                        "{format_bch_auto(props.total_bch_sats)}"
                    }
                }
            }
            if props.shipping_sats > 0 {
                div { class: "flex justify-between text-sm",
                    span { class: "text-muted-foreground", "Shipping" }
                    span { "⚡{shipping_formatted} sats" }
                }
            }
            div { class: "border-t border-border my-2" }
            div { class: "flex justify-between font-bold text-lg items-start gap-3",
                span { "Total" }
                div { class: "text-right space-y-0.5",
                    if show_sats {
                        div { class: "text-amber-500", "⚡{grand_total_formatted} sats" }
                    }
                    if show_scruple {
                        div { class: "text-teal-500", "{format_scruple_auto(props.total_grains)}" }
                    }
                    if show_bch {
                        div { class: "text-emerald-600 dark:text-emerald-400", "{format_bch_auto(props.total_bch_sats)}" }
                    }
                }
            }
        }
    }
}
