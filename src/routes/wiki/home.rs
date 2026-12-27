//! Wiki Home Route — Dedicated Encyclopedia & Knowledge Graph Hub (`/wiki`).
use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    BookOpenIcon, CompassIcon, PenSquareIcon, SearchIcon, XIcon,
};
use crate::components::{
    LoadMoreNotice, NewItemsNotice, PublishQueueIndicator, WikiCardSearchResult, WikiCardSkeleton,
    WikiGrid, WotTogglePill,
};
use crate::hooks::{
    use_new_feed_items_typed, use_paginated_feed, use_stale_guard, FeedPage,
    LiveSubscriptionFilter, Paint,
};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::relay::USER_RELAYS_APPLIED;
use crate::stores::social::wot_store;
use crate::stores::wiki_store::{self, CachedWikiPage};
use crate::stores::{auth_store, nostr_client};
use crate::utils::nip54::{normalize_wiki_dtag, KIND_WIKI_ARTICLE};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind, PublicKey};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WikiLens {
    Discover,
    Following,
    Topics,
    MyPages,
}

impl WikiLens {
    const fn label(self) -> &'static str {
        match self {
            WikiLens::Discover => "Discover",
            WikiLens::Following => "Following",
            WikiLens::Topics => "Topics",
            WikiLens::MyPages => "My Pages",
        }
    }
}

const ALL_LENSES: [WikiLens; 4] = [
    WikiLens::Discover,
    WikiLens::Following,
    WikiLens::Topics,
    WikiLens::MyPages,
];

#[derive(Clone, PartialEq, Eq)]
struct WikiFeedQuery {
    lens: WikiLens,
    topic: Option<String>,
    wot_only: bool,
}

const WIKI_PAGE_SIZE: usize = 40;
const WOT_MAX_SPARSE_PAGES: usize = 4;
const WOT_MIN_RESULTS: usize = 8;

async fn fetch_wiki_feed_page(
    query: WikiFeedQuery,
    until: Option<u64>,
    _paint: Paint<CachedWikiPage>,
) -> Result<FeedPage<CachedWikiPage>, String> {
    let wot_filter = matches!(query.lens, WikiLens::Discover | WikiLens::Topics)
        && query.wot_only
        && wot_store::is_wot_active();

    match query.lens {
        WikiLens::MyPages => {
            let Some(pk_hex) = auth_store::get_pubkey() else {
                return Ok(FeedPage::ending_at(
                    Vec::new(),
                    |p: &CachedWikiPage| p.event.created_at.as_secs(),
                    Some(false),
                ));
            };
            let pk = PublicKey::from_hex(&pk_hex).map_err(|e| e.to_string())?;
            let pages = wiki_store::fetch_wiki_pages_by_authors(vec![pk], WIKI_PAGE_SIZE, until).await?;
            let more = pages.len() >= WIKI_PAGE_SIZE;
            return Ok(FeedPage::ending_at(
                pages,
                |p: &CachedWikiPage| p.event.created_at.as_secs().saturating_sub(1),
                Some(more),
            ));
        }
        WikiLens::Following => {
            let followed: Vec<PublicKey> = match nostr_client::fetch_followed_pubkeys().await {
                Ok(nostr_client::FollowedAuthors::Ready(authors)) => authors,
                _ => Vec::new(),
            };
            if followed.is_empty() {
                return Ok(FeedPage::ending_at(
                    Vec::new(),
                    |p: &CachedWikiPage| p.event.created_at.as_secs(),
                    Some(false),
                ));
            }
            let pages =
                wiki_store::fetch_wiki_pages_by_authors(followed, WIKI_PAGE_SIZE, until).await?;
            let more = pages.len() >= WIKI_PAGE_SIZE;
            return Ok(FeedPage::ending_at(
                pages,
                |p: &CachedWikiPage| p.event.created_at.as_secs().saturating_sub(1),
                Some(more),
            ));
        }
        WikiLens::Discover | WikiLens::Topics => {}
    }

    let mut cursor = until;
    let mut collected: Vec<CachedWikiPage> = Vec::new();
    let mut seen: HashSet<(PublicKey, String)> = HashSet::new();
    let mut has_more = false;
    let max_rounds = if wot_filter { WOT_MAX_SPARSE_PAGES } else { 1 };

    for _ in 0..max_rounds {
        let raw = if let Some(ref topic) = query.topic {
            wiki_store::fetch_wiki_pages_by_hashtag(topic, WIKI_PAGE_SIZE, cursor).await?
        } else {
            wiki_store::fetch_wiki_pages(WIKI_PAGE_SIZE, cursor).await?
        };
        let raw_len = raw.len();
        let next_cursor = raw
            .iter()
            .map(|p| p.event.created_at.as_secs())
            .min()
            .map(|t| t.saturating_sub(1));

        for p in raw {
            let key = (p.event.pubkey, p.article.identifier.clone());
            if !seen.insert(key) {
                continue;
            }
            if wot_filter && !wot_store::is_known_or_trusted(&p.event.pubkey.to_hex()) {
                continue;
            }
            collected.push(p);
        }

        has_more = raw_len >= WIKI_PAGE_SIZE && next_cursor.is_some() && next_cursor != cursor;
        cursor = next_cursor;
        if !has_more || !wot_filter || collected.len() >= WOT_MIN_RESULTS {
            break;
        }
    }

    collected.sort_compact_by_key(|p| std::cmp::Reverse(p.event.created_at));
    Ok(FeedPage {
        items: collected,
        next: cursor,
        more: Some(has_more),
        keep_painted: false,
    })
}

/// Wiki hub page (`/wiki`).
#[component]
pub fn WikiHome() -> Element {
    let nav = use_navigator();
    let mut active_lens = use_signal(|| WikiLens::Discover);
    let mut selected_topic = use_signal(|| None::<String>);
    let mut wot_only = use_signal(|| false);

    // Dual-path search (instant `#d` jump + NIP-50 full-text search).
    let mut search_query = use_signal(String::new);
    let mut search_results = use_signal(|| None::<Vec<CachedWikiPage>>);
    let mut searching = use_signal(|| false);
    let search_guard = use_stale_guard();

    // Load user's NIP-51 kind 10101 (wiki authors) & kind 10102 (wiki relays) once ready.
    use_effect(move || {
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_applied = *USER_RELAYS_APPLIED.read();
        if has_signer && relays_applied {
            spawn(async move {
                wiki_store::load_current_user_wiki_prefs().await;
            });
        }
    });

    let _wot_ver = *wot_store::WOT_VERSION.read();
    let wot_active = wot_store::is_wot_active();
    let cur_lens = *active_lens.read();
    let cur_topic = selected_topic.read().clone();
    let cur_wot_only = *wot_only.read();

    let query_key = WikiFeedQuery {
        lens: cur_lens,
        topic: if cur_lens == WikiLens::Topics || cur_topic.is_some() {
            cur_topic.clone()
        } else {
            None
        },
        wot_only: cur_wot_only && wot_active,
    };

    let feed = use_paginated_feed(
        query_key,
        || {
            let has_signer = *nostr_client::HAS_SIGNER.read();
            let relays_applied = *USER_RELAYS_APPLIED.read();
            !(has_signer && !relays_applied)
        },
        fetch_wiki_feed_page,
        |p: &CachedWikiPage| (p.event.pubkey, p.article.identifier.clone()),
    );

    // Live subscription for newly published wiki articles keyed by `(pubkey, d-tag)`.
    let new_items = use_new_feed_items_typed(
        &feed,
        Some(LiveSubscriptionFilter::Global(
            Filter::new().kind(Kind::Custom(KIND_WIKI_ARTICLE)),
        )),
        (cur_lens, cur_topic.clone(), cur_wot_only && wot_active),
        |p: &CachedWikiPage| (p.event.pubkey, p.article.identifier.clone()),
        |ev: &Event| (ev.pubkey, ev.tags.identifier().unwrap_or_default().to_string()),
        move |ev: &Event| ev.kind == Kind::Custom(KIND_WIKI_ARTICLE),
    );

    // Debounced dual-path search (`#d` + NIP-50).
    use_effect(move || {
        let q = search_query.read().clone();
        let trimmed = q.trim().to_string();
        if trimmed.is_empty() {
            search_results.set(None);
            searching.set(false);
            return;
        }
        if trimmed.len() < 2 {
            return;
        }
        let token = search_guard.bump();
        searching.set(true);
        spawn(async move {
            crate::platform::timer::sleep_ms(300).await;
            if search_guard.is_stale(token) {
                return;
            }
            match wiki_store::search_wiki_pages(&trimmed, 50).await {
                Ok(results) => {
                    if !search_guard.is_stale(token) {
                        search_results.set(Some(results));
                    }
                }
                Err(e) => {
                    log::error!("Wiki search failed: {e}");
                    if !search_guard.is_stale(token) {
                        search_results.set(Some(Vec::new()));
                    }
                }
            }
            if !search_guard.is_stale(token) {
                searching.set(false);
            }
        });
    });

    // Trending `#t` topic pills extracted from loaded pages.
    let trending_topics = use_memo(move || {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for p in feed.items.read().iter() {
            for t in &p.article.topics {
                let clean = t.trim().to_lowercase();
                if !clean.is_empty() {
                    *counts.entry(clean).or_insert(0) += 1;
                }
            }
        }
        let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
        ranked.sort_compact_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.into_iter().take(14).map(|(t, _)| t).collect::<Vec<_>>()
    });

    let is_searching = !search_query.read().trim().is_empty();
    let normalized_jump_slug = normalize_wiki_dtag(&search_query.read());
    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
    let items_snapshot = feed.items.read().clone();
    let initial_loading = !*feed.ready.read() || (*feed.loading.read() && items_snapshot.is_empty());

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            // 52px frosted sticky header (Section 8A — Dedicated Encyclopedia Identity)
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center gap-2.5",
                    div { class: "lg:hidden shrink-0",
                        MobileMenuAvatarTrigger {}
                    }
                    h1 { class: "nb-font-editorial text-lg sm:text-xl font-bold tracking-tight text-foreground shrink-0",
                        "Wiki"
                    }
                    div { class: "flex-1 max-w-md ml-auto relative",
                        SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                        input {
                            r#type: "text",
                            placeholder: "Search topics or jump to slug (e.g. nip-54)...",
                            class: "w-full h-9 pl-9 pr-8 bg-muted/60 rounded-full border border-border/60 text-sm text-foreground placeholder:text-muted-foreground focus:border-primary/60 focus:bg-background focus:outline-hidden transition",
                            value: "{search_query}",
                            oninput: move |e| search_query.set(e.value()),
                            onkeydown: move |e: KeyboardEvent| {
                                if e.key() == Key::Enter {
                                    let slug = normalize_wiki_dtag(&search_query.peek());
                                    if !slug.is_empty() {
                                        nav.push(Route::WikiSlug { slug, prefer: None });
                                    }
                                }
                            },
                        }
                        if !search_query.read().is_empty() {
                            button {
                                r#type: "button",
                                aria_label: "Clear search",
                                class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-0.5 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer",
                                onclick: move |_| {
                                    search_query.set(String::new());
                                    search_results.set(None);
                                },
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                    if matches!(cur_lens, WikiLens::Discover | WikiLens::Topics) {
                        WotTogglePill {
                            active: cur_wot_only && wot_active,
                            compact: true,
                            on_toggle: move |_| {
                                let next = !*wot_only.peek();
                                wot_only.set(next);
                            },
                        }
                    }
                    div { class: "lg:hidden shrink-0",
                        PublishQueueIndicator {}
                    }
                }
                // Row 2: Underline lens tabs
                nav { class: "px-3 sm:px-4 flex items-center gap-5 overflow-x-auto scrollbar-hide border-t border-border/40",
                    for lens in ALL_LENSES {
                        button {
                            key: "{lens.label()}",
                            r#type: "button",
                            class: if cur_lens == lens {
                                "py-2.5 text-sm font-semibold text-foreground border-b-2 border-primary transition whitespace-nowrap shrink-0 cursor-pointer"
                            } else {
                                "py-2.5 text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent transition whitespace-nowrap shrink-0 cursor-pointer"
                            },
                            onclick: move |_| {
                                active_lens.set(lens);
                                if lens != WikiLens::Topics {
                                    selected_topic.set(None);
                                }
                            },
                            "{lens.label()}"
                        }
                    }
                }
            }

            div { class: "max-w-7xl mx-auto px-3 sm:px-4 py-4 space-y-4",
                // Trending #topic horizontal pill rail
                if !is_searching && (!trending_topics().is_empty() || cur_topic.is_some()) {
                    div { class: "flex items-center gap-2 overflow-x-auto scrollbar-hide pb-1",
                        button {
                            r#type: "button",
                            class: if cur_topic.is_none() {
                                "px-3 py-1 rounded-full text-xs font-medium bg-blue-500 text-white shrink-0 cursor-pointer"
                            } else {
                                "px-3 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:bg-accent hover:text-foreground shrink-0 cursor-pointer"
                            },
                            onclick: move |_| selected_topic.set(None),
                            "All topics"
                        }
                        for t in trending_topics().iter() {
                            {
                                let active = cur_topic.as_deref() == Some(t.as_str());
                                let t_click = t.clone();
                                rsx! {
                                    button {
                                        key: "tp-{t}",
                                        r#type: "button",
                                        class: if active {
                                            "px-3 py-1 rounded-full text-xs font-medium bg-blue-500 text-white shrink-0 cursor-pointer"
                                        } else {
                                            "px-3 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:bg-accent hover:text-foreground shrink-0 cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            selected_topic.set(Some(t_click.clone()));
                                            active_lens.set(WikiLens::Topics);
                                        },
                                        "#{t}"
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some(ref err) = *feed.error.read() {
                    div { class: "rounded-2xl bg-destructive/10 border border-destructive/30 p-4 flex items-center justify-between gap-3 text-sm text-destructive",
                        span { "Error loading wiki pages: {err}" }
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 rounded-full bg-destructive text-destructive-foreground text-xs font-medium cursor-pointer shrink-0",
                            onclick: move |_| feed.refresh.call(()),
                            "Retry"
                        }
                    }
                }

                if is_searching {
                    div { class: "space-y-3",
                        div { class: "flex items-center justify-between gap-3 flex-wrap",
                            div { class: "flex items-center gap-2 text-sm text-muted-foreground",
                                if *searching.read() {
                                    span { class: "animate-pulse", "Searching wiki relays..." }
                                } else if let Some(ref res) = *search_results.read() {
                                    span { "Found {res.len()} pages for \"{search_query}\"" }
                                }
                            }
                            if !normalized_jump_slug.is_empty() {
                                Link {
                                    to: Route::WikiSlug {
                                        slug: normalized_jump_slug.clone(),
                                        prefer: None,
                                    },
                                    class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-xs font-medium bg-primary/10 text-primary hover:bg-primary/20 transition",
                                    "Open topic /{normalized_jump_slug} →"
                                }
                            }
                        }
                        if *searching.read() && search_results.read().as_ref().is_none_or(|r| r.is_empty()) {
                            div { class: "grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-4",
                                for i in 0..6 {
                                    WikiCardSkeleton { key: "wsearch-sk-{i}" }
                                }
                            }
                        } else if let Some(ref res) = *search_results.read() {
                            if res.is_empty() {
                                div { class: "text-center py-14 px-4 space-y-4",
                                    div { class: "nb-orb-surface w-14 h-14 mx-auto rounded-2xl flex items-center justify-center text-muted-foreground",
                                        SearchIcon { class: "w-6 h-6".to_string() }
                                    }
                                    div { class: "space-y-1 max-w-md mx-auto",
                                        h3 { class: "text-base font-semibold text-foreground", "No Wiki Articles Matched" }
                                        p { class: "text-sm text-muted-foreground",
                                            "No pages matched \"{search_query}\". You can start this topic yourself."
                                        }
                                    }
                                    if is_authenticated && !normalized_jump_slug.is_empty() {
                                        Link {
                                            to: Route::WikiNew {
                                                edit: None,
                                                fork: None,
                                                topic: Some(normalized_jump_slug.clone()),
                                            },
                                            class: "inline-flex items-center gap-2 px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition",
                                            PenSquareIcon { class: "w-4 h-4".to_string() }
                                            "Create \"{normalized_jump_slug}\""
                                        }
                                    }
                                }
                            } else {
                                div { class: "rounded-2xl bg-card border border-border/60 shadow-xs divide-y divide-border/60 overflow-hidden",
                                    for page in res.iter() {
                                        WikiCardSearchResult {
                                            key: "{page.event.id.to_hex()}",
                                            page: page.clone(),
                                            highlight: Some(search_query.read().clone()),
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    NewItemsNotice {
                        count: *new_items.count.read(),
                        singular: "wiki page",
                        plural: "wiki pages",
                        sticky_top_class: None,
                        on_show: move |_| new_items.show.call(()),
                    }
                    if initial_loading {
                        div { class: "grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-4",
                            for i in 0..6 {
                                WikiCardSkeleton { key: "winit-sk-{i}" }
                            }
                        }
                    } else if items_snapshot.is_empty() {
                        if matches!(cur_lens, WikiLens::Discover | WikiLens::Topics) && cur_wot_only && wot_active {
                            div { class: "text-center py-14 px-4 space-y-4",
                                div { class: "nb-orb-surface w-14 h-14 mx-auto rounded-2xl flex items-center justify-center text-primary",
                                    CompassIcon { class: "w-7 h-7".to_string() }
                                }
                                div { class: "space-y-1 max-w-md mx-auto",
                                    h3 { class: "text-base font-semibold text-foreground",
                                        "No Wiki Pages in Your Web of Trust"
                                    }
                                    p { class: "text-sm text-muted-foreground",
                                        "No accounts in your Web of Trust matched this view in recent pages."
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition cursor-pointer",
                                    onclick: move |_| wot_only.set(false),
                                    "Show all Wiki pages"
                                }
                            }
                        } else {
                            div { class: "text-center py-14 px-4 space-y-4",
                                div { class: "nb-orb-surface w-14 h-14 mx-auto rounded-2xl flex items-center justify-center text-primary",
                                    BookOpenIcon { class: "w-7 h-7".to_string() }
                                }
                                div { class: "space-y-1 max-w-md mx-auto",
                                    h3 { class: "text-base font-semibold text-foreground",
                                        match cur_lens {
                                            WikiLens::MyPages => "You Haven't Published Any Wiki Pages Yet",
                                            WikiLens::Following => "No Wiki Pages From People You Follow",
                                            _ => "No Wiki Pages Found",
                                        }
                                    }
                                    p { class: "text-sm text-muted-foreground",
                                        "Contribute to the decentralized NIP-54 encyclopedia using Djot or AsciiDoc with wikilinks."
                                    }
                                }
                                if is_authenticated {
                                    Link {
                                        to: Route::WikiNew {
                                            edit: None,
                                            fork: None,
                                            topic: cur_topic.clone(),
                                        },
                                        class: "inline-flex items-center gap-2 px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition",
                                        PenSquareIcon { class: "w-4 h-4".to_string() }
                                        "Create Page"
                                    }
                                }
                            }
                        }
                    } else {
                        WikiGrid {
                            pages: items_snapshot,
                            loading: false,
                        }
                        if feed.load_more_error.read().is_some() {
                            LoadMoreNotice {
                                on_retry: move |_| feed.retry_load_more.call(()),
                            }
                        }
                        div {
                            id: "{feed.sentinel_id}",
                            class: "py-6 flex items-center justify-center",
                            if *feed.loading_more.read() {
                                div { class: "grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-4 w-full",
                                    for i in 0..3 {
                                        WikiCardSkeleton { key: "wmore-sk-{i}" }
                                    }
                                }
                            } else if !*feed.has_more.read() {
                                p { class: "text-xs text-muted-foreground", "End of wiki pages" }
                            }
                        }
                    }
                }
            }
        }
    }
}
