//! Live Checkout Authority Pre-Flight Verification Banner (`authority.rs`).

use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, RefreshIcon, ShieldIcon, SpinnerIcon,
};
use crate::stores::shop_store::{self, CheckoutPreflightReport, ProductAuthorityIssue};
use dioxus::prelude::*;

#[component]
pub fn CheckoutAuthorityBanner(
    report: Option<CheckoutPreflightReport>,
    #[props(default)] error: Option<String>,
    verifying: bool,
    on_reverify: EventHandler<()>,
) -> Element {
    if verifying && report.is_none() {
        return rsx! {
            div { class: "rounded-2xl border border-border/80 bg-card px-4 py-3 flex items-center gap-2.5 text-xs text-muted-foreground",
                SpinnerIcon { class: "w-4 h-4 animate-spin text-primary shrink-0" }
                span { "Verifying live listing availability, stock, pricing, and merchant NIP-17 inboxes..." }
            }
        };
    }

    if let Some(err) = error {
        return rsx! {
            div { class: "rounded-2xl border border-destructive/40 bg-destructive/10 p-4 space-y-2 text-xs",
                div { class: "flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 font-bold text-destructive",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0" }
                        span { "Live Listing Verification Failed" }
                    }
                    button {
                        r#type: "button",
                        disabled: verifying,
                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-destructive text-destructive-foreground font-semibold cursor-pointer",
                        onclick: move |_| on_reverify.call(()),
                        RefreshIcon { class: "w-3 h-3" }
                        "Retry Verification"
                    }
                }
                p { class: "text-destructive/90", "{err}" }
            }
        };
    }

    let Some(rep) = report else {
        return rsx! {};
    };

    let blocking = rep.blocking_issues();
    let warnings = rep.warnings();

    if blocking.is_empty() && warnings.is_empty() {
        return rsx! {
            div { class: "rounded-2xl border border-emerald-500/30 bg-emerald-500/8 px-4 py-2.5 flex items-center justify-between gap-2 text-xs",
                div { class: "flex items-center gap-2 text-emerald-700 dark:text-emerald-300 font-medium",
                    ShieldIcon { class: "w-4 h-4 shrink-0" }
                    span {
                        "Live checkout authority verified · {rep.merchant_authorities.len()} merchant(s) ready"
                    }
                }
                button {
                    r#type: "button",
                    disabled: verifying,
                    class: "inline-flex items-center gap-1 text-[11px] font-semibold text-muted-foreground hover:text-foreground transition cursor-pointer",
                    onclick: move |_| on_reverify.call(()),
                    RefreshIcon { class: "w-3 h-3" }
                    if verifying { "Checking..." } else { "Re-check" }
                }
            }
        };
    }

    let refreshed_products = rep.refreshed_products.clone();

    rsx! {
        div { class: "space-y-2.5",
            if !blocking.is_empty() {
                div { class: "rounded-2xl border border-destructive/40 bg-destructive/10 p-4 space-y-2.5 text-xs",
                    div { class: "flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-2 font-bold text-destructive",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0" }
                            span { "Action Required Before Payment ({blocking.len()})" }
                        }
                        button {
                            r#type: "button",
                            disabled: verifying,
                            class: "inline-flex items-center gap-1 px-2 py-1 rounded-lg border border-destructive/40 text-destructive hover:bg-destructive/15 font-semibold cursor-pointer",
                            onclick: move |_| on_reverify.call(()),
                            RefreshIcon { class: "w-3 h-3" }
                            "Re-verify"
                        }
                    }
                    ul { class: "space-y-1.5 text-destructive/95",
                        for (idx, issue) in blocking.iter().enumerate() {
                            li { key: "blk-{idx}", class: "flex flex-wrap items-center justify-between gap-2",
                                span { "{issue.message()}" }
                                match issue {
                                    ProductAuthorityIssue::Deleted { coordinate, .. }
                                    | ProductAuthorityIssue::Expired { coordinate, .. } => {
                                        let coord = coordinate.clone();
                                        rsx! {
                                            button {
                                                r#type: "button",
                                                class: "px-2 py-0.5 rounded bg-destructive text-destructive-foreground font-semibold cursor-pointer",
                                                onclick: move |_| {
                                                    let naddr_opt = shop_store::CART_ITEMS
                                                        .peek()
                                                        .iter()
                                                        .find(|i| i.product.coordinate.eq_ignore_ascii_case(&coord))
                                                        .map(|i| i.product.naddr.clone());
                                                    if let Some(na) = naddr_opt {
                                                        shop_store::remove_from_cart(&na);
                                                        on_reverify.call(());
                                                    }
                                                },
                                                "Remove Item"
                                            }
                                        }
                                    }
                                    ProductAuthorityIssue::MissingBuyerInbox => rsx! {
                                        Link {
                                            to: crate::route_paths::settings_relays(),
                                            class: "px-2 py-0.5 rounded bg-destructive text-destructive-foreground font-semibold",
                                            "Configure Relays"
                                        }
                                    },
                                    _ => rsx! {},
                                }
                            }
                        }
                    }
                }
            }

            if !warnings.is_empty() {
                div { class: "rounded-2xl border border-amber-500/40 bg-amber-500/10 p-4 space-y-2.5 text-xs",
                    div { class: "flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-2 font-bold text-amber-700 dark:text-amber-300",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0" }
                            span { "Listing Prices Updated ({warnings.len()})" }
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-amber-600 text-white font-semibold hover:bg-amber-700 transition cursor-pointer",
                            onclick: move |_| {
                                for prod in refreshed_products.values() {
                                    shop_store::refresh_cart_product_snapshot(prod);
                                }
                                on_reverify.call(());
                            },
                            CheckCircleIcon { class: "w-3.5 h-3.5" }
                            "Accept Updated Prices"
                        }
                    }
                    ul { class: "space-y-1 text-amber-800 dark:text-amber-200",
                        for (idx, w) in warnings.iter().enumerate() {
                            li { key: "warn-{idx}", "{w.message()}" }
                        }
                    }
                }
            }
        }
    }
}
