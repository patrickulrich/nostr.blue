use super::feed_loader::fetch_saved_articles_by_coords;
use crate::components::icons::{BookOpenIcon, BookmarkIcon, ClockIcon, LockIcon, XIcon};
use crate::components::{
    ArticleCard, ArticleCardVariant, ArticleStreamRowSkeleton, ResilientImage,
};
use crate::hooks::use_stale_guard;
use crate::services::aggregation::InteractionCounts;
use crate::stores::article_progress::{
    dismiss_progress, list_continue_reading, ArticleReadingProgress,
};
use crate::stores::bookmarks::{self, BookmarkedEventsStoreStoreExt, BOOKMARKED_EVENTS};
use crate::stores::{auth_store, nostr_client};
use crate::utils::article_meta::get_coordinate;
use dioxus::prelude::*;
use nostr_sdk::prelude::Event;
use std::collections::HashMap;

/// Dedicated Reading List lens combining local "Continue Reading" progress and
/// NIP-51 Kind `10003` saved `30023:*` articles (public + encrypted private).
#[component]
pub fn ArticlesReadingListView(
    counts: HashMap<String, InteractionCounts>,
    progress_map: HashMap<String, u8>,
    on_tag_click: EventHandler<String>,
    on_browse_global: EventHandler<()>,
) -> Element {
    let mut continue_reading = use_signal(list_continue_reading);
    let mut saved_articles = use_signal(Vec::<Event>::new);
    let mut loading_saved = use_signal(|| false);
    let mut load_error = use_signal(|| None::<String>);
    let fetch_guard = use_stale_guard();

    let bookmarked_article_coords = use_memo(move || {
        BOOKMARKED_EVENTS
            .resolve()
            .data()
            .read()
            .iter()
            .filter(|r| r.starts_with("30023:"))
            .cloned()
            .collect::<Vec<String>>()
    });

    use_effect(move || {
        let _active_pk = auth_store::AUTH_STATE.read().pubkey.clone();
        continue_reading.set(list_continue_reading());
    });

    use_effect(move || {
        let _active_pk = auth_store::AUTH_STATE.read().pubkey.clone();
        let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
        let coords = bookmarked_article_coords.read().clone();
        let stamp = fetch_guard.bump();
        let session_gen = auth_store::session_generation();
        if !client_ready {
            return;
        }
        if coords.is_empty() {
            saved_articles.set(Vec::new());
            loading_saved.set(false);
            load_error.set(None);
            return;
        }
        loading_saved.set(true);
        load_error.set(None);
        spawn(async move {
            match fetch_saved_articles_by_coords(&coords).await {
                Ok(events) => {
                    if fetch_guard.is_stale(stamp) || !auth_store::session_current(session_gen) {
                        return;
                    }
                    saved_articles.set(events);
                }
                Err(e) => {
                    if fetch_guard.is_stale(stamp) || !auth_store::session_current(session_gen) {
                        return;
                    }
                    load_error.set(Some(e));
                }
            }
            if !fetch_guard.is_stale(stamp) && auth_store::session_current(session_gen) {
                loading_saved.set(false);
            }
        });
    });

    let in_progress_items = continue_reading.read().clone();
    let saved_items = saved_articles.read().clone();
    let has_signer = *nostr_client::HAS_SIGNER.read();

    rsx! {
        div { class: "max-w-[920px] mx-auto space-y-10",
            // 1. Continue Reading shelf (local-first progress memory)
            if !in_progress_items.is_empty() {
                section { class: "space-y-4",
                    div { class: "flex items-center justify-between border-b border-border pb-2",
                        div { class: "flex items-center gap-2",
                            ClockIcon { class: "w-4 h-4 text-blue-500".to_string() }
                            h2 { class: "text-xs font-bold uppercase tracking-[0.15em] text-muted-foreground",
                                "Continue Reading"
                            }
                        }
                        span { class: "text-xs text-muted-foreground tabular-nums",
                            "{in_progress_items.len()} in progress"
                        }
                    }
                    div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                        for item in in_progress_items {
                            ContinueReadingCard {
                                key: "cr-{item.coordinate}",
                                item: item.clone(),
                                on_dismiss: move |coord: String| {
                                    dismiss_progress(&coord);
                                    continue_reading.set(list_continue_reading());
                                },
                            }
                        }
                    }
                }
            }

            // 2. Saved Articles (NIP-51 Kind 10003 `30023:*` bookmarks)
            section { class: "space-y-4",
                div { class: "flex items-center justify-between border-b border-border pb-2",
                    div { class: "flex items-center gap-2",
                        BookmarkIcon { class: "w-4 h-4 text-blue-500".to_string(), filled: true }
                        h2 { class: "text-xs font-bold uppercase tracking-[0.15em] text-muted-foreground",
                            "Saved Articles"
                        }
                    }
                    if !saved_items.is_empty() {
                        span { class: "text-xs text-muted-foreground tabular-nums",
                            "{saved_items.len()} saved"
                        }
                    }
                }

                if let Some(ref err) = *load_error.read() {
                    div { class: "p-4 rounded-xl bg-destructive/10 border border-destructive/30 text-sm text-destructive",
                        "Could not load saved articles: {err}"
                    }
                }

                if *loading_saved.read() && saved_items.is_empty() {
                    div { class: "space-y-2",
                        for i in 0..3 {
                            ArticleStreamRowSkeleton { key: "saved-skel-{i}" }
                        }
                    }
                } else if saved_items.is_empty() {
                    div { class: "py-14 px-6 text-center rounded-2xl border border-dashed border-border bg-card/40 space-y-3",
                        div { class: "w-12 h-12 rounded-full bg-blue-500/10 text-blue-500 flex items-center justify-center mx-auto",
                            BookOpenIcon { class: "w-6 h-6".to_string() }
                        }
                        h3 { class: "nb-font-editorial text-xl font-bold text-foreground",
                            "Your Reading List is empty"
                        }
                        p { class: "text-sm text-muted-foreground max-w-md mx-auto",
                            if has_signer {
                                "Tap the bookmark icon on any essay to save it to your NIP-51 reading list across devices."
                            } else {
                                "Sign in to sync saved essays with your NIP-51 bookmark list, or start reading any article to track local progress."
                            }
                        }
                        div { class: "pt-2",
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-full text-sm font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-sm hover:opacity-95 transition cursor-pointer",
                                onclick: move |_| on_browse_global.call(()),
                                "Explore Essays"
                            }
                        }
                    }
                } else {
                    div { class: "divide-y divide-border/60",
                        for ev in saved_items {
                            {
                                let coord = get_coordinate(&ev);
                                let is_private = coord
                                    .as_deref()
                                    .is_some_and(bookmarks::is_privately_bookmarked);
                                let prog = coord
                                    .as_deref()
                                    .and_then(|c| progress_map.get(c).copied());
                                rsx! {
                                    div {
                                        key: "saved-{ev.id}",
                                        class: "relative",
                                        if is_private {
                                            div { class: "pt-3 px-2 sm:px-3 flex items-center gap-1 text-[11px] font-medium text-muted-foreground",
                                                LockIcon { class: "w-3 h-3".to_string() }
                                                span { "Private NIP-51 Bookmark" }
                                            }
                                        }
                                        ArticleCard {
                                            event: ev.clone(),
                                            variant: ArticleCardVariant::StreamRow,
                                            counts: counts.get(&ev.id.to_hex()).cloned(),
                                            progress_pct: prog,
                                            on_tag_click: Some(on_tag_click),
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

#[component]
fn ContinueReadingCard(
    item: ArticleReadingProgress,
    on_dismiss: EventHandler<String>,
) -> Element {
    let remaining_mins = {
        let rem_ratio = (100u8.saturating_sub(item.scroll_pct)) as f64 / 100.0;
        ((item.read_time_mins.max(1) as f64) * rem_ratio)
            .ceil()
            .max(1.0) as usize
    };
    let coord_dismiss = item.coordinate.clone();
    rsx! {
        div { class: "group relative bg-card rounded-xl border border-border overflow-hidden hover:border-blue-500/45 transition",
            Link {
                to: crate::route_paths::address(&(item.naddr.clone())),
                class: "flex items-center gap-3.5 p-3.5 pr-10",
                if let Some(ref img) = item.image {
                    div { class: "w-16 h-16 rounded-lg bg-muted overflow-hidden shrink-0 border border-border/50",
                        ResilientImage {
                            url: img.clone(),
                            alt: item.title.clone(),
                            class: "w-full h-full object-cover".to_string(),
                            container_class: "w-full h-full".to_string(),
                            author_pubkey: Some(item.author_pubkey.clone()),
                            reserve_aspect: false,
                        }
                    }
                }
                div { class: "min-w-0 flex-1 space-y-1.5",
                    h3 { class: "nb-font-editorial text-sm sm:text-base font-bold text-foreground group-hover:text-blue-500 transition-colors line-clamp-2 leading-snug",
                        "{item.title}"
                    }
                    div { class: "flex items-center gap-2 text-xs text-muted-foreground tabular-nums",
                        span { class: "font-medium text-blue-500", "{item.scroll_pct}% read" }
                        span { "·" }
                        span { "~{remaining_mins}m left" }
                    }
                }
            }
            button {
                r#type: "button",
                aria_label: "Remove from continue reading",
                title: "Dismiss",
                class: "absolute top-2.5 right-2.5 p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    on_dismiss.call(coord_dismiss.clone());
                },
                XIcon { class: "w-3.5 h-3.5".to_string() }
            }
            div { class: "h-1 w-full bg-muted",
                div {
                    class: "h-full bg-blue-500",
                    style: "width: {item.scroll_pct}%;",
                }
            }
        }
    }
}
