//! CartSummary component - displays cart totals (separating Bitcoin sats and Scruple grains)
use crate::utils::format::format_sats_with_separator;
use dioxus::prelude::*;
use nostrblue_protocol::scruple_tips::format_scruple_auto;

#[derive(Props, Clone, PartialEq)]
pub struct CartSummaryProps {
    pub total_sats: u64,
    #[props(default = 0)]
    pub total_grains: u64,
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
    let show_sats = grand_total > 0 || props.total_grains == 0;
    let show_scruple = props.total_grains > 0;
    rsx! {
        div { class: "bg-card border border-border rounded-lg p-4 space-y-3",
            h3 { class: "font-semibold text-lg mb-3", "Order Summary" }
            if show_sats {
                div { class: "flex justify-between text-sm",
                    span { class: "text-muted-foreground",
                        {
                            let suffix = if props.item_count != 1 { "s" } else { "" };
                            if show_scruple {
                                "Bitcoin Subtotal".to_string()
                            } else {
                                format!("Subtotal ({} item{})", props.item_count, suffix)
                            }
                        }
                    }
                    span { "⚡{subtotal_formatted} sats" }
                }
            }
            if show_scruple {
                div { class: "flex justify-between text-sm",
                    span { class: "text-muted-foreground",
                        if show_sats {
                            "Scruple Subtotal"
                        } else {
                            "Subtotal"
                        }
                    }
                    span { class: "text-teal-500 font-medium",
                        "℈ {format_scruple_auto(props.total_grains)}"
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
                        div { class: "text-teal-500", "℈ {format_scruple_auto(props.total_grains)}" }
                    }
                }
            }
        }
    }
}
