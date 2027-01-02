use super::ViewerHeader;
use crate::components::mostro::order_detail_body::OrderDetailBody;
use crate::components::ApiInitializingState;
use crate::hooks::{use_nostr_resource_public_for, NostrResourceState};
use crate::stores::p2p_store;
use dioxus::prelude::*;

#[component]
pub fn P2POrderViewer(naddr: String) -> Element {
    let order = use_nostr_resource_public_for(&naddr, |naddr: String| async move {
        if let Some(cached) = p2p_store::get_cached_order(&naddr) {
            return Ok(cached);
        }
        match p2p_store::fetch_order_by_naddr(&naddr).await {
            Ok(Some(fetched)) => Ok(fetched),
            Ok(None) => Err("Order not found".to_string()),
            Err(e) => Err(e),
        }
    });
    let order_state = order.state();
    rsx! {
        div { class: "bg-background",
            ViewerHeader {
                back_to: Some(crate::route_paths::mostro_home().into()),
                title: "Order Detail".to_string(),
            }
            div { class: "pt-[var(--shell-warning-dock-height,0px)] lg:pt-0",
            match &*order_state.read() {
                NostrResourceState::Initializing => rsx! {
                    ApiInitializingState { item_label: "order" }
                },
                NostrResourceState::Loading => rsx! {
                    div { class: "max-w-3xl mx-auto px-4 py-5 space-y-4 animate-pulse",
                        div { class: "h-20 rounded-2xl bg-muted" }
                        div { class: "h-56 rounded-2xl bg-muted" }
                        div { class: "h-24 rounded-2xl bg-muted" }
                    }
                },
                NostrResourceState::Error(err) => rsx! {
                    div { class: "max-w-md mx-auto px-4 py-12 text-center space-y-3",
                        p { class: "text-sm text-destructive", "{err}" }
                        Link {
                            to: crate::route_paths::mostro_home(),
                            class: "inline-block px-4 py-2 rounded-xl bg-primary text-primary-foreground text-sm font-semibold",
                            "Back to Mostro"
                        }
                    }
                },
                NostrResourceState::Loaded(ord) => rsx! {
                    OrderDetailBody { order: ord.clone() }
                },
                NostrResourceState::AuthRequired => rsx! {},
            }
            }
        }
    }
}
