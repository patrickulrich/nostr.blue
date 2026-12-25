//! Curated Collections Directory (`/marketplace/collections`).
//!
//! Displays NIP-99 `kind 30405` Product Collections with cover imagery,
//! curator attribution + `WotAuthorCue`, and item counts.

use super::header::{ShopHeader, ShopHubTab};
use crate::components::icons::{GlobeIcon, ShoppingBagIcon};
use crate::components::{ResilientImage, WotAuthorCue};
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::stores::social::wot_store::{self, TrustVerdict};
use crate::stores::{nostr_client, profiles, shop_store};
use crate::utils::format::truncate_pubkey;
use crate::utils::nip99::ProductCollection;
use dioxus::prelude::*;

#[component]
pub fn ShopCollections() -> Element {
    let mut collections = use_signal(|| shop_store::ALL_COLLECTIONS.peek().clone());
    let mut loading = use_signal(|| collections.peek().is_empty());
    let mut wot_only = use_signal(|| false);
    let mut query = use_signal(String::new);
    let load_guard = use_stale_guard();

    use_effect(move || {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = load_guard.bump();
        loading.set(true);
        spawn(async move {
            if let Ok(list) = shop_store::fetch_all_collections(80).await {
                if load_guard.current() != stamp {
                    return;
                }
                let pks: Vec<String> = list.iter().map(|c| c.pubkey.clone()).take(32).collect();
                spawn(async move {
                    let _ = profiles::fetch_profiles_batch(pks).await;
                });
                collections.set(list);
            }
            if load_guard.current() == stamp {
                loading.set(false);
            }
        });
    });

    let visible: Vec<ProductCollection> = {
        let q = query.read().trim().to_ascii_lowercase();
        let wot = *wot_only.read();
        collections
            .read()
            .iter()
            .filter(|c| !c.products.is_empty())
            .filter(|c| {
                if !wot || !wot_store::is_wot_active() {
                    return true;
                }
                let v = wot_store::get_trust_snapshot(&c.pubkey)
                    .verdict(wot_store::configured_min_score());
                matches!(
                    v,
                    TrustVerdict::SelfUser
                        | TrustVerdict::DirectFollow { .. }
                        | TrustVerdict::SecondHop { .. }
                        | TrustVerdict::Nip85Trusted { .. }
                )
            })
            .filter(|c| {
                q.is_empty()
                    || c.title.to_ascii_lowercase().contains(&q)
                    || c.summary
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(&q)
            })
            .cloned()
            .collect()
    };

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
            ShopHeader {
                active_tab: ShopHubTab::Collections,
                wot_only: Some(*wot_only.read()),
                on_toggle_wot: Some(EventHandler::new(move |_| {
                    wot_only.with_mut(|v| *v = !*v);
                })),
                initial_search: query.read().clone(),
                on_search_change: Some(EventHandler::new(move |val| query.set(val))),
            }

            div { class: "max-w-6xl mx-auto px-4 py-6 space-y-6",
                div { class: "flex flex-wrap items-end justify-between gap-3",
                    div {
                        h1 { class: "text-xl font-bold text-foreground", "Curated Collections" }
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "Lookbooks, seasonal drops, and hand-picked NIP-99 collections (kind 30405)."
                        }
                    }
                    span { class: "text-xs font-medium px-2.5 py-1 rounded-full bg-muted text-muted-foreground",
                        "{visible.len()} collections"
                    }
                }

                if *loading.read() && visible.is_empty() {
                    div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                        for i in 0..6 {
                            div {
                                key: "c-skel-{i}",
                                class: "rounded-2xl border border-border bg-card overflow-hidden animate-pulse",
                                div { class: "aspect-[16/9] bg-muted" }
                                div { class: "p-4 space-y-2",
                                    div { class: "h-4 bg-muted rounded w-2/3" }
                                    div { class: "h-3 bg-muted rounded w-1/2" }
                                }
                            }
                        }
                    }
                } else if visible.is_empty() {
                    div { class: "rounded-2xl border border-border bg-card p-12 text-center space-y-3",
                        GlobeIcon { class: "w-10 h-10 text-muted-foreground/50 mx-auto" }
                        h2 { class: "text-base font-semibold text-foreground", "No collections found" }
                        p { class: "text-xs text-muted-foreground max-w-sm mx-auto",
                            "Collections created by merchants will appear here as relays sync."
                        }
                    }
                } else {
                    div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                        for col in visible.iter() {
                            {
                                let prof = profiles::get_profile_tracked(&col.pubkey);
                                let author_name = prof
                                    .as_ref()
                                    .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or_else(|| truncate_pubkey(&col.pubkey));
                                rsx! {
                                    Link {
                                        key: "col-{col.coordinate}",
                                        to: Route::ShopCollection { naddr: col.naddr.clone() },
                                        class: "group rounded-2xl border border-border/80 bg-card hover:border-primary/50 hover:shadow-md overflow-hidden flex flex-col transition",
                                        div { class: "relative aspect-[16/9] bg-muted/40 overflow-hidden",
                                            if let Some(ref img) = col.image {
                                                ResilientImage {
                                                    url: img.clone(),
                                                    alt: col.title.clone(),
                                                    class: "w-full h-full object-cover group-hover:scale-[1.03] transition-transform duration-300".to_string(),
                                                }
                                            } else {
                                                div { class: "w-full h-full flex items-center justify-center text-muted-foreground/40",
                                                    ShoppingBagIcon { class: "w-10 h-10" }
                                                }
                                            }
                                            span { class: "absolute bottom-2.5 right-2.5 px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-background/90 text-foreground backdrop-blur-sm border border-border/60",
                                                "{col.products.len()} items"
                                            }
                                        }
                                        div { class: "p-4 space-y-2 flex-1 flex flex-col",
                                            h2 { class: "text-sm font-bold text-foreground group-hover:text-primary line-clamp-1 transition",
                                                "{col.title}"
                                            }
                                            if let Some(ref summary) = col.summary.as_ref().or(col.description.as_ref()) {
                                                p { class: "text-xs text-muted-foreground line-clamp-2 flex-1",
                                                    "{summary}"
                                                }
                                            }
                                            div { class: "pt-2 border-t border-border/60 flex items-center gap-1.5 text-xs text-muted-foreground",
                                                span { class: "truncate", "by {author_name}" }
                                                WotAuthorCue { author_pubkey: col.pubkey.clone() }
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
