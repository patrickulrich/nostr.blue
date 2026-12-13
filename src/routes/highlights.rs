//! Highlights Feed Page (NIP-84 Kind 9802)
//!
//! Displays a feed of highlights with Following/Global toggle.
use crate::components::{ClientInitializing, HighlightCard, HighlightCardSkeleton, LoadMoreNotice};
use crate::hooks::{use_paginated_feed, FeedPage, Paint};
use crate::stores::{auth_store, nostr_client};
use crate::utils::nip84::{self, Highlight};
use dioxus::prelude::*;
use nostr::key::PublicKey;

/// How many highlights a page holds, in both feeds.
const PAGE_SIZE: usize = 30;

#[derive(Clone, Copy, PartialEq, Debug)]
enum FeedType {
    Following,
    Global,
}

impl FeedType {
    fn label(&self) -> &'static str {
        match self {
            FeedType::Following => "Following",
            FeedType::Global => "Global",
        }
    }
}

/// A page of highlights; the next starts just before its last.
fn highlights_page(highlights: Vec<Highlight>) -> FeedPage<Highlight> {
    FeedPage::sized(highlights, |highlight: &Highlight| highlight.created_at.saturating_sub(1), PAGE_SIZE)
}

#[component]
pub fn Highlights() -> Element {
    let mut requested_feed = use_signal(|| FeedType::Following);
    let mut effective_feed = use_signal(|| FeedType::Following);
    let mut show_dropdown = use_signal(|| false);
    let current_type = *requested_feed.read();
    let feed = use_paginated_feed(
        current_type,
        || true,
        move |current: FeedType, until: Option<u64>, paint: Paint<Highlight>| {
            let mut effective_feed = effective_feed;
            async move {
                match current {
                    FeedType::Global => {
                        let page = highlights_page(nip84::fetch_global_highlights(PAGE_SIZE, until).await?);
                        if until.is_none() {
                            paint.if_current(|| effective_feed.set(FeedType::Global));
                        }
                        Ok(page)
                    }
                    FeedType::Following => match load_following_highlights(until).await {
                        // Nobody followed to show: the global feed stands
                        // in for the first page, and the toggle says so.
                        Ok((highlights, true)) if until.is_none() => {
                            paint.if_current(|| effective_feed.set(FeedType::Global));
                            Ok(highlights_page(highlights))
                        }
                        // While paging, the feed keeps its type and ends here.
                        Ok((_, true)) => Ok(highlights_page(Vec::new())),
                        Ok((highlights, false)) => {
                            if until.is_none() {
                                paint.if_current(|| effective_feed.set(FeedType::Following));
                            }
                            Ok(highlights_page(highlights))
                        }
                        Err(e) => Err(e),
                    },
                }
            }
        },
        |highlight: &Highlight| highlight.event.id,
    );

    if !*feed.ready.read() {
        return rsx! {
            ClientInitializing {}
        };
    }
    rsx! {
        div { class: "flex flex-col min-h-screen",
            div { class: "sticky top-0 z-20 bg-background/95 backdrop-blur-sm border-b border-border",
                div { class: "max-w-[600px] mx-auto px-4 py-3 flex items-center justify-between",
                    h1 { class: "text-xl font-bold", "Highlights" }
                    div { class: "relative",
                        button {
                            class: "px-3 py-1.5 rounded-lg bg-accent hover:bg-accent/80 flex items-center gap-2 text-sm font-medium transition-colors",
                            onclick: move |_| show_dropdown.toggle(),
                            "{effective_feed.read().label()}"
                            svg {
                                "aria-hidden": "true",
                                xmlns: "http://www.w3.org/2000/svg",
                                class: "w-4 h-4",
                                fill: "none",
                                view_box: "0 0 24 24",
                                stroke: "currentColor",
                                stroke_width: "2",
                                path {
                                    stroke_linecap: "round",
                                    stroke_linejoin: "round",
                                    d: "M19 9l-7 7-7-7",
                                }
                            }
                        }
                        if *show_dropdown.read() {
                            div {
                                class: "absolute right-0 mt-2 w-40 bg-card border border-border rounded-lg shadow-lg z-50",
                                onclick: move |_| show_dropdown.set(false),
                                button {
                                    class: if *effective_feed.read() == FeedType::Following { "w-full px-4 py-2 text-left hover:bg-accent rounded-t-lg transition-colors bg-accent/50" } else { "w-full px-4 py-2 text-left hover:bg-accent rounded-t-lg transition-colors" },
                                    onclick: move |_| {
                                        requested_feed.set(FeedType::Following);
                                        effective_feed.set(FeedType::Following);
                                    },
                                    "Following"
                                }
                                button {
                                    class: if *effective_feed.read() == FeedType::Global { "w-full px-4 py-2 text-left hover:bg-accent rounded-b-lg transition-colors bg-accent/50" } else { "w-full px-4 py-2 text-left hover:bg-accent rounded-b-lg transition-colors" },
                                    onclick: move |_| {
                                        requested_feed.set(FeedType::Global);
                                        effective_feed.set(FeedType::Global);
                                    },
                                    "Global"
                                }
                            }
                        }
                    }
                }
            }
            div { class: "flex-1 p-4 max-w-[600px] mx-auto w-full",
                if let Some(err) = feed.error.read().as_ref() {
                    div { class: "text-center py-8 text-destructive", "Error loading highlights: {err}" }
                } else if (*feed.loading.read() || !*feed.settled.read()) && feed.items.read().is_empty() {
                    div { class: "space-y-4",
                        for _ in 0..5 {
                            HighlightCardSkeleton {}
                        }
                    }
                } else if feed.items.read().is_empty() {
                    div { class: "text-center py-12 text-muted-foreground",
                        div { class: "text-4xl mb-4", "📝" }
                        h2 { class: "text-lg font-semibold mb-2", "No highlights found" }
                        p { class: "text-sm",
                            if *effective_feed.read() == FeedType::Following {
                                "People you follow haven't shared any highlights yet."
                            } else {
                                "No highlights available. Be the first to highlight something!"
                            }
                        }
                    }
                } else {
                    div { class: "space-y-4",
                        for highlight in feed.items.read().iter() {
                            HighlightCard {
                                key: "{highlight.event.id}",
                                event: highlight.event.clone(),
                            }
                        }
                        if feed.load_more_error.read().is_some() {
                            LoadMoreNotice {
                                on_retry: move |_| feed.retry_load_more.call(()),
                            }
                        }
                        div { id: "{feed.sentinel_id}", class: "h-4" }
                        if (*feed.loading.read() || *feed.loading_more.read()) && !feed.items.read().is_empty() {
                            div { class: "py-4", HighlightCardSkeleton {} }
                        }
                        if !*feed.has_more.read() && !feed.items.read().is_empty() {
                            div { class: "text-center py-8 text-muted-foreground text-sm",
                                "You've reached the end"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Load highlights from people the user follows.
/// Returns `(highlights, did_fallback)`, the second true when the global
/// feed stood in — there is nobody followed to show.
async fn load_following_highlights(until: Option<u64>) -> Result<(Vec<Highlight>, bool), String> {
    let pubkey_hex = match auth_store::get_pubkey() {
        Some(pk) => pk,
        None => {
            log::info!("User not authenticated, falling back to global highlights");
            let highlights = load_global_highlights(until).await?;
            return Ok((highlights, true));
        }
    };
    let contacts = match nostr_client::fetch_contacts(pubkey_hex.clone()).await {
        Ok(contacts) => contacts,
        Err(e) => {
            log::warn!(
                "Failed to fetch contacts: {}, falling back to global feed",
                e
            );
            let highlights = load_global_highlights(until).await?;
            return Ok((highlights, true));
        }
    };
    if contacts.is_empty() {
        log::info!("User doesn't follow anyone, showing global highlights");
        let highlights = load_global_highlights(until).await?;
        return Ok((highlights, true));
    }
    log::info!("User follows {} accounts", contacts.len());
    let mut authors = Vec::new();
    for contact in contacts.iter() {
        if let Ok(pk) = PublicKey::parse(contact) {
            authors.push(pk);
        }
    }
    if authors.is_empty() {
        log::warn!("No valid contact pubkeys, falling back to global feed");
        let highlights = load_global_highlights(until).await?;
        return Ok((highlights, true));
    }
    let highlights = nip84::fetch_highlights_by_authors(authors, PAGE_SIZE, until).await?;
    Ok((highlights, false))
}

/// Load global highlights (discovery feed)
async fn load_global_highlights(until: Option<u64>) -> Result<Vec<Highlight>, String> {
    nip84::fetch_global_highlights(PAGE_SIZE, until).await
}
