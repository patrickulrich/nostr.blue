use crate::components::TakeMostroButton;
use crate::components::{
    ApiInitializingState, P2PLayerBadge, P2PNetworkBadge, P2PStatusBadge, P2PTypeBadge,
};
use crate::hooks::{use_nostr_resource_public, NostrResourceState};
use crate::routes::Route;
use crate::stores::p2p_store;
use crate::utils::duration::format_duration_verbose;
use crate::utils::format::format_sats_with_separator;
use crate::utils::nip69::{FiatAmount, P2POrder};
use crate::utils::time::format_relative_time;
use dioxus::prelude::*;
use nostr::types::time::Timestamp;
#[component]
pub fn P2POrderViewer(naddr: String) -> Element {
    let navigator = navigator();
    let naddr_clone = naddr.clone();
    let order = use_nostr_resource_public(move || {
        let naddr = naddr_clone.clone();
        async move {
            if let Some(cached) = p2p_store::get_cached_order(&naddr) {
                return Ok(cached);
            }
            match p2p_store::fetch_order_by_naddr(&naddr).await {
                Ok(Some(fetched)) => Ok(fetched),
                Ok(None) => Err("Order not found".to_string()),
                Err(e) => Err(e),
            }
        }
    });
    let order_state = order.state();
    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-20 bg-background/95 backdrop-blur border-b border-border p-4",
                div { class: "flex items-center gap-4",
                    button {
                        class: "p-2 hover:bg-accent rounded-lg transition",
                        onclick: move |_| {
                            navigator.go_back();
                        },
                        svg {
                            "aria-hidden": "true",
                            class: "w-5 h-5",
                            xmlns: "http://www.w3.org/2000/svg",
                            fill: "none",
                            view_box: "0 0 24 24",
                            stroke: "currentColor",
                            stroke_width: "2",
                            path { d: "M19 12H5M12 19l-7-7 7-7" }
                        }
                    }
                    h1 { class: "text-xl font-bold", "Order Details" }
                }
            }
            match &*order_state.read() {
                NostrResourceState::Initializing => rsx! {
                    ApiInitializingState { item_label: "order" }
                },
                NostrResourceState::Loading => rsx! {
                    div { class: "p-4 space-y-4 animate-pulse",
                        div { class: "h-8 w-32 bg-muted rounded" }
                        div { class: "h-12 w-48 bg-muted rounded" }
                        div { class: "h-6 w-64 bg-muted rounded" }
                        div { class: "h-20 w-full bg-muted rounded" }
                    }
                },
                NostrResourceState::Error(err) => rsx! {
                    div { class: "p-8 text-center",
                        p { class: "text-red-500 mb-4", "{err}" }
                        Link {
                            to: Route::MostroHome {},
                            class: "text-primary hover:underline",
                            "Back to Mostro"
                        }
                    }
                },
                NostrResourceState::Loaded(ord) => rsx! {
                    OrderDetailContent { order: ord.clone() }
                },
                NostrResourceState::AuthRequired => rsx! {},
            }
        }
    }
}
#[component]
fn OrderDetailContent(order: P2POrder) -> Element {
    let amount_display = match &order.fiat_amount {
        FiatAmount::Fixed(amt) => format!("{:.2} {}", amt, order.currency),
        FiatAmount::Range { min, max } => {
            format!("{:.2} - {:.2} {}", min, max, order.currency)
        }
    };
    let premium_display = order.premium.map(|p| {
        if p >= 0.0 {
            format!("+{:.2}%", p)
        } else {
            format!("{:.2}%", p)
        }
    });
    let sats_display = if order.amount_sats > 0 {
        format!("{} sats", format_sats_with_separator(order.amount_sats))
    } else {
        "Market rate".to_string()
    };
    rsx! {
        div { class: "p-4 space-y-6",
            div { class: "flex items-center justify-between",
                P2PTypeBadge { order_type: order.order_type }
                P2PStatusBadge { status: order.status }
            }
            div { class: "bg-card border border-border rounded-lg p-4",
                h3 { class: "text-sm font-medium text-muted-foreground mb-2", "Amount" }
                div { class: "text-3xl font-bold mb-2", "{amount_display}" }
                div { class: "flex items-center gap-4 text-sm text-muted-foreground",
                    span { class: "flex items-center gap-1", "⚡ {sats_display}" }
                    if let Some(premium) = &premium_display {
                        span { class: if order.premium.unwrap_or(0.0) >= 0.0 { "text-green-500" } else { "text-red-500" },
                            "{premium} premium"
                        }
                    }
                }
            }
            div { class: "bg-card border border-border rounded-lg p-4",
                h3 { class: "text-sm font-medium text-muted-foreground mb-3", "Payment Methods" }
                div { class: "flex flex-wrap gap-2",
                    for method in order.payment_methods.iter() {
                        span { class: "px-3 py-1.5 bg-muted rounded-lg text-sm", "{method}" }
                    }
                }
            }
            div { class: "bg-card border border-border rounded-lg p-4",
                h3 { class: "text-sm font-medium text-muted-foreground mb-3", "Network" }
                div { class: "flex items-center gap-3",
                    P2PLayerBadge { layer: order.layer }
                    P2PNetworkBadge { network: order.network }
                }
            }
            if let Some(bond) = order.bond {
                div { class: "bg-card border border-border rounded-lg p-4",
                    h3 { class: "text-sm font-medium text-muted-foreground mb-2", "Bond Required" }
                    p { class: "text-lg font-medium", "{bond}%" }
                }
            }
            div { class: "bg-card border border-border rounded-lg p-4",
                h3 { class: "text-sm font-medium text-muted-foreground mb-3", "Maker" }
                if let Some(name) = &order.maker_name {
                    p { class: "font-medium mb-2", "{name}" }
                }
                if let Some(rating) = &order.rating {
                    div { class: "flex items-center gap-2 text-sm",
                        span { "⭐ {rating.average():.1}" }
                        span { class: "text-muted-foreground", "({rating.total_reviews} reviews)" }
                    }
                }
                Link {
                    to: Route::Profile {
                        pubkey: crate::utils::nips::nip19_urls::profile_route_id(&order.pubkey),
                    },
                    class: "text-sm text-primary hover:underline mt-2 inline-block",
                    "View Profile"
                }
            }
            div { class: "bg-card border border-border rounded-lg p-4",
                h3 { class: "text-sm font-medium text-muted-foreground mb-3", "Platform" }
                if let Some(platform) = &order.platform {
                    p { class: "font-medium mb-2", "{platform}" }
                }
                if order.platform.as_deref() == Some("mostro") {
                    TakeMostroButton { order: order.clone() }
                } else if let Some(source) = &order.source {
                    if let Some(href) = crate::utils::validation::safe_external_href(source) {
                        a {
                            href: "{href}",
                            target: "_blank",
                            rel: "noopener noreferrer",
                            class: "text-sm text-primary hover:underline flex items-center gap-1",
                            "View on platform"
                            svg {
                                "aria-hidden": "true",
                                class: "w-4 h-4",
                                xmlns: "http://www.w3.org/2000/svg",
                                fill: "none",
                                view_box: "0 0 24 24",
                                stroke: "currentColor",
                                stroke_width: "2",
                                path { d: "M10 6H6a2 2 0 00-2 2v10a2 2 0 002 2h10a2 2 0 002-2v-4M14 4h6m0 0v6m0-6L10 14" }
                            }
                        }
                    }
                }
            }
            div { class: "text-sm text-muted-foreground space-y-1",
                p { "Created: {format_relative_time(Timestamp::from(order.created_at))}" }
                if let Some(_expires_at) = order.expires_at {
                    if let Some(remaining) = order.time_remaining() {
                        p { class: if remaining < 3600 { "text-red-500" } else { "" },
                            "Expires in: {format_duration_verbose(remaining)}"
                        }
                    } else {
                        p { class: "text-red-500", "Expired" }
                    }
                }
            }
        }
    }
}
