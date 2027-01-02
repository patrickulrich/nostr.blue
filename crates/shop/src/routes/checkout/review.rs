//! Checkout Step 1: Fulfillment Lane & Asset Partition Review (`review.rs`).

use super::authority::CheckoutAuthorityBanner;
use super::state::{batch_lane_label, CheckoutFormState, CheckoutFormStateStoreExt, CheckoutStep};
use crate::components::icons::{InfoIcon, MailIcon, ShoppingBagIcon};
use crate::components::ResilientImage;
use crate::services::payments::asset::PaymentAsset;
use crate::stores::{profiles, shop_store};
use crate::utils::format::{format_npub_short, format_sats_with_separator};
use crate::utils::nip99::CartItem;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr_plural;
use nostrblue_protocol::bch_tips::format_bch_auto;
use nostrblue_protocol::nip99_commerce::CheckoutBatch;
use nostrblue_protocol::scruple_tips::format_scruple_auto;

#[component]
pub fn ReviewStep(
    batches: Vec<CheckoutBatch>,
    active_batch: CheckoutBatch,
    active_items: Vec<CartItem>,
    effective_asset: PaymentAsset,
    active_total_sats: u64,
    active_total_bch_sats: u64,
    active_total_grains: u64,
    all_active_are_fiat: bool,
    fiat_bch_quote_total: Option<u64>,
    has_physical_shipping: bool,
    has_disallowed_digital: bool,
    preflight: Option<shop_store::CheckoutPreflightReport>,
    preflight_error: Option<String>,
    verifying: bool,
    on_reverify: EventHandler<()>,
) -> Element {
    let navigator = use_navigator();
    let form = use_context::<Store<CheckoutFormState>>();
    let grouped = shop_store::group_cart_by_merchant(&active_items);
    let has_blocking = preflight
        .as_ref()
        .is_some_and(|r| !r.blocking_issues().is_empty());
    let can_continue = !verifying
        && preflight.is_some()
        && preflight_error.is_none()
        && !has_blocking
        && !has_disallowed_digital
        && !active_items.is_empty();

    rsx! {
        div { class: "space-y-5",
            // Lane selector when cart contains multiple fulfillment lanes or assets
            if batches.len() > 1 {
                div { class: "rounded-2xl border border-primary/25 bg-primary/8 p-4 space-y-2.5",
                    div { class: "flex items-center gap-2 text-xs font-semibold text-foreground",
                        InfoIcon { class: "w-4 h-4 text-primary shrink-0" }
                        span { "Your cart has {batches.len()} checkout lanes — select one to check out now:" }
                    }
                    div { class: "flex flex-wrap gap-2",
                        for b in batches.iter() {
                            {
                                let b_key = b.batch_key.clone();
                                let is_sel = b.batch_key == active_batch.batch_key;
                                let lbl = batch_lane_label(b);
                                let qty_sum: u32 = b.items.iter().map(|i| i.quantity).sum();
                                rsx! {
                                    button {
                                        key: "lane-{b_key}",
                                        r#type: "button",
                                        class: if is_sel {
                                            "px-3 py-1.5 rounded-xl text-xs font-semibold bg-primary text-primary-foreground cursor-pointer"
                                        } else {
                                            "px-3 py-1.5 rounded-xl text-xs font-medium border border-border bg-card hover:bg-accent text-foreground cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            form.selected_batch_key().set(Some(b_key.clone()));
                                        },
                                        "{lbl} ({qty_sum})"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Live authority pre-flight verification banner
            CheckoutAuthorityBanner {
                report: preflight,
                error: preflight_error,
                verifying,
                on_reverify,
            }

            // Play Store compliance notice for digital items
            if has_disallowed_digital {
                div { class: "rounded-2xl border border-amber-500/40 bg-amber-500/10 p-4 space-y-2.5 text-xs",
                    p { class: "font-semibold text-foreground",
                        "Digital goods checkout is arranged directly with the seller on this build."
                    }
                    p { class: "text-muted-foreground",
                        "Message the seller via encrypted Nostr DM or remove digital items from this lane to continue with physical shipping."
                    }
                    if let Some(first) = active_items.first() {
                        {
                            let pk = first.product.pubkey.clone();
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground cursor-pointer",
                                    onclick: move |_| {
                                        crate::stores::dms::open_conversation_with(pk.clone());
                                        navigator.push(crate::route_paths::dms());
                                    },
                                    MailIcon { class: "w-3.5 h-3.5" }
                                    "Message Seller"
                                }
                            }
                        }
                    }
                }
            }

            // Fiat-to-BCH settlement preference (feature-gated cleanly off for Play Store)
            {
                #[cfg(feature = "bch")]
                if all_active_are_fiat && fiat_bch_quote_total.is_some() {
                    let pay_bch = *form.pay_fiat_in_bch().read();
                    rsx! {
                        div { class: "rounded-2xl border border-border bg-card p-3.5 flex items-center justify-between gap-3 text-xs",
                            div {
                                p { class: "font-semibold text-foreground", "Settlement Currency for Fiat Items" }
                                p { class: "text-muted-foreground", "Pay fiat-denominated listings in Bitcoin (Lightning/Cashu) or Bitcoin Cash." }
                            }
                            div { class: "inline-flex rounded-xl bg-muted p-0.5 shrink-0",
                                button {
                                    r#type: "button",
                                    class: if !pay_bch {
                                        "px-2.5 py-1 rounded-lg text-xs font-semibold bg-background text-foreground cursor-pointer"
                                    } else {
                                        "px-2.5 py-1 rounded-lg text-xs text-muted-foreground cursor-pointer"
                                    },
                                    onclick: move |_| form.pay_fiat_in_bch().set(false),
                                    "BTC"
                                }
                                button {
                                    r#type: "button",
                                    class: if pay_bch {
                                        "px-2.5 py-1 rounded-lg text-xs font-semibold bg-emerald-600 text-white cursor-pointer"
                                    } else {
                                        "px-2.5 py-1 rounded-lg text-xs text-muted-foreground cursor-pointer"
                                    },
                                    onclick: move |_| form.pay_fiat_in_bch().set(true),
                                    "BCH"
                                }
                            }
                        }
                    }
                } else {
                    rsx! {}
                }
                #[cfg(not(feature = "bch"))]
                {
                    let _ = (all_active_are_fiat, fiat_bch_quote_total);
                    rsx! {}
                }
            }

            // Grouped merchant item list
            div { class: "space-y-3",
                for (merchant_pk, items) in grouped.iter() {
                    {
                        let name = profiles::get_profile_tracked(merchant_pk)
                            .and_then(|p| p.display_name.or(p.name))
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| format_npub_short(merchant_pk));
                        rsx! {
                            div {
                                key: "rev-m-{merchant_pk}",
                                class: "rounded-2xl border border-border/80 bg-card p-4 space-y-3",
                                div { class: "flex items-center justify-between text-xs font-semibold text-muted-foreground pb-2 border-b border-border/60",
                                    span { "{name}" }
                                    span {
                                        {
                                            let count = items.len();
                                            tr_plural("marketplace.items", count as u64, &[("count", &count.to_string())])
                                        }
                                    }
                                }
                                for item in items.iter() {
                                    {
                                        let img = item.product.images.first().map(|i| i.url.clone());
                                        rsx! {
                                            div {
                                                key: "rev-it-{item.product.naddr}",
                                                class: "flex items-center gap-3",
                                                if let Some(ref url) = img {
                                                    ResilientImage {
                                                        url: url.clone(),
                                                        alt: item.product.title.clone(),
                                                        class: "w-14 h-14 rounded-xl object-cover shrink-0 bg-muted".to_string(),
                                                    }
                                                } else {
                                                    div { class: "w-14 h-14 rounded-xl bg-muted flex items-center justify-center shrink-0",
                                                        ShoppingBagIcon { class: "w-5 h-5 text-muted-foreground" }
                                                    }
                                                }
                                                div { class: "min-w-0 flex-1",
                                                    p { class: "text-sm font-semibold text-foreground truncate", "{item.product.title}" }
                                                    p { class: "text-xs text-muted-foreground",
                                                        "Qty {item.quantity} · {item.product.price.display_compact()}"
                                                    }
                                                    if item.fulfillment_mode.as_deref() == Some("pickup") {
                                                        span { class: "inline-block mt-1 text-[10px] font-semibold px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                            "Event Market Pickup"
                                                        }
                                                    } else if item.product.format.is_digital() {
                                                        span { class: "inline-block mt-1 text-[10px] font-semibold px-2 py-0.5 rounded-full bg-primary/12 text-primary",
                                                            "Digital Delivery"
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

            // Lane Subtotal Card
            div { class: "rounded-2xl border border-border bg-card p-4 flex items-center justify-between text-sm",
                span { class: "text-muted-foreground font-medium", "Items Subtotal" }
                span { class: "font-bold font-mono text-foreground tabular-nums",
                    match effective_asset {
                        PaymentAsset::BtcSats => format!("{} sats", format_sats_with_separator(active_total_sats)),
                        PaymentAsset::BchSats => format_bch_auto(active_total_bch_sats),
                        PaymentAsset::ScrupleGrains => format_scruple_auto(active_total_grains),
                    }
                }
            }

            button {
                r#type: "button",
                disabled: !can_continue,
                class: "w-full py-3.5 rounded-2xl text-sm font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                onclick: move |_| {
                    if !can_continue {
                        return;
                    }
                    if has_physical_shipping {
                        form.step().set(CheckoutStep::Shipping);
                    } else {
                        form.step().set(CheckoutStep::Payment);
                    }
                },
                if verifying {
                    "Verifying Live Listings..."
                } else if has_physical_shipping {
                    "Continue to Shipping & Presets"
                } else {
                    "Continue to Payment"
                }
            }
        }
    }
}
