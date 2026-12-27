//! Publications Home Route — Dedicated Library & Book Reader Hub (`/publications`).
//!
//! Features:
//! - 52px frosted sticky header (dedicated Library chrome: `MobileMenuAvatarTrigger`,
//!   `.nb-font-editorial` title, inline debounced NIP-50 + `book::` search, `WotTogglePill`,
//!   subtle `/citations` research link, Grid/List toggle, `PublishQueueIndicator`; no header `+`)
//! - Underline lenses: `Following | Global | Bookshelf (NKBIP-04) | My Publications`
//! - `.scrollbar-hide` `PublicationType` catalog pills + trending `#topic` pills
//! - `use_paginated_feed` + `use_new_feed_items_typed` + `HAS_SIGNER`/`USER_RELAYS_APPLIED`
//!   gating + `is_likely_future` + broadcast-spam filtering + `LoadMoreNotice`.
use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    BookOpenIcon, BookmarkIcon, FolderIcon, GridIcon, ListIcon, PenSquareIcon, SearchIcon, XIcon,
};
use crate::components::{
    LoadMoreNotice, NewItemsNotice, PublicationCardCompact, PublicationCardSkeleton,
    PublicationGrid, PublishQueueIndicator, WotTogglePill,
};
use crate::hooks::{
    use_new_feed_items_typed, use_paginated_feed, use_stale_guard, FeedPage,
    LiveSubscriptionFilter, Paint,
};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::publication_store::{self, PublicationIndex, PublicationType, KIND_INDEX};
use crate::stores::relay::USER_RELAYS_APPLIED;
use crate::stores::social::{content_policy, wot_store};
use crate::stores::{auth_store, directory_store, nostr_client};
use crate::utils::nkbip08::extract_book_wikilinks;
use crate::utils::pagination::is_likely_future;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind, PublicKey};
use std::collections::{HashMap, HashSet};

const PAGE_SIZE: usize = 24;
const WOT_MAX_SPARSE_PAGES: usize = 4;
const WOT_MIN_RESULTS: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum ViewMode {
    #[default]
    Grid,
    List,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LibraryLens {
    Global,
    Following,
    Bookshelf,
    MyPublications,
}

impl LibraryLens {
    const fn label(self) -> &'static str {
        match self {
            Self::Following => "Following",
            Self::Global => "Global",
            Self::Bookshelf => "Bookshelf",
            Self::MyPublications => "My Publications",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct PublicationsQuery {
    lens: LibraryLens,
    pub_type: Option<PublicationType>,
    topic: Option<String>,
    wot_only: bool,
}

async fn fetch_publications_feed_page(
    query: PublicationsQuery,
    until: Option<u64>,
    _paint: Paint<PublicationIndex>,
) -> std::result::Result<FeedPage<PublicationIndex>, String> {
    let wot_filter = query.wot_only && wot_store::is_wot_active();

    match query.lens {
        LibraryLens::Bookshelf => {
            if !*nostr_client::HAS_SIGNER.peek() {
                return Ok(FeedPage::ending_at(
                    Vec::new(),
                    |p: &PublicationIndex| p.event.created_at.as_secs(),
                    Some(false),
                ));
            }
            let shelf = match directory_store::fetch_user_bookshelf().await? {
                Some(dir) => dir,
                None => {
                    return Ok(FeedPage::ending_at(
                        Vec::new(),
                        |p: &PublicationIndex| p.event.created_at.as_secs(),
                        Some(false),
                    ));
                }
            };
            let (_tree, all_dirs) =
                directory_store::fetch_directory_subtree(&shelf, 4).await;
            let coords = directory_store::collect_bookshelf_publication_coords(&shelf, &all_dirs);
            let mut items = publication_store::fetch_publications_by_coordinates(&coords).await?;
            if let Some(pt) = query.pub_type {
                items.retain(|p| p.pub_type == pt);
            }
            if let Some(ref topic) = query.topic {
                items.retain(|p| p.topics.iter().any(|t| t.eq_ignore_ascii_case(topic)));
            }
            return Ok(FeedPage::ending_at(
                items,
                |p: &PublicationIndex| p.event.created_at.as_secs(),
                Some(false),
            ));
        }
        LibraryLens::MyPublications => {
            let Some(pk_hex) = auth_store::get_pubkey() else {
                return Ok(FeedPage::ending_at(
                    Vec::new(),
                    |p: &PublicationIndex| p.event.created_at.as_secs(),
                    Some(false),
                ));
            };
            let pk = PublicKey::from_hex(&pk_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
            let mut items =
                publication_store::fetch_publications_by_authors(vec![pk], PAGE_SIZE, until)
                    .await?;
            let raw_len = items.len();
            let next_cursor = items
                .iter()
                .map(|p| p.event.created_at.as_secs())
                .min()
                .map(|t| t.saturating_sub(1));
            items.retain(|p| !is_likely_future(p.event.created_at));
            if let Some(pt) = query.pub_type {
                items.retain(|p| p.pub_type == pt);
            }
            if let Some(ref topic) = query.topic {
                items.retain(|p| p.topics.iter().any(|t| t.eq_ignore_ascii_case(topic)));
            }
            return Ok(FeedPage {
                items,
                next: next_cursor,
                more: Some(raw_len >= PAGE_SIZE && next_cursor.is_some()),
                keep_painted: false,
            });
        }
        LibraryLens::Following => {
            let followed: Vec<PublicKey> = match nostr_client::fetch_followed_pubkeys().await {
                Ok(nostr_client::FollowedAuthors::Ready(authors)) => authors,
                _ => Vec::new(),
            };
            if followed.is_empty() {
                return Ok(FeedPage::ending_at(
                    Vec::new(),
                    |p: &PublicationIndex| p.event.created_at.as_secs(),
                    Some(false),
                ));
            }
            let mut items =
                publication_store::fetch_publications_by_authors(followed, PAGE_SIZE, until)
                    .await?;
            let raw_len = items.len();
            let next_cursor = items
                .iter()
                .map(|p| p.event.created_at.as_secs())
                .min()
                .map(|t| t.saturating_sub(1));
            items.retain(|p| !is_likely_future(p.event.created_at));
            if let Some(pt) = query.pub_type {
                items.retain(|p| p.pub_type == pt);
            }
            if let Some(ref topic) = query.topic {
                items.retain(|p| p.topics.iter().any(|t| t.eq_ignore_ascii_case(topic)));
            }
            return Ok(FeedPage {
                items,
                next: next_cursor,
                more: Some(raw_len >= PAGE_SIZE && next_cursor.is_some()),
                keep_painted: false,
            });
        }
        LibraryLens::Global => {}
    }

    let mut cursor = until;
    let mut collected: Vec<PublicationIndex> = Vec::new();
    let mut seen: HashSet<(PublicKey, String)> = HashSet::new();
    let mut has_more = false;
    let max_rounds = if wot_filter || query.pub_type.is_some() {
        WOT_MAX_SPARSE_PAGES
    } else {
        1
    };

    for _ in 0..max_rounds {
        let raw = if let Some(ref topic) = query.topic {
            publication_store::fetch_publications_by_hashtag(topic, PAGE_SIZE, cursor).await?
        } else {
            publication_store::fetch_publications(PAGE_SIZE, cursor).await?
        };
        let raw_len = raw.len();
        let next_cursor = raw
            .iter()
            .map(|p| p.event.created_at.as_secs())
            .min()
            .map(|t| t.saturating_sub(1));

        for p in raw {
            if is_likely_future(p.event.created_at) {
                continue;
            }
            let is_trusted = wot_store::is_known_or_trusted(&p.event.pubkey.to_hex());
            if !matches!(
                content_policy::check_broadcast_spam_readonly(&p.event, is_trusted),
                nostrblue_protocol::anti_spam::SpamVerdict::Clean
            ) {
                continue;
            }
            let key = (p.event.pubkey, p.d_tag.clone());
            if !seen.insert(key) {
                continue;
            }
            if wot_filter && !wot_store::is_known_or_trusted(&p.event.pubkey.to_hex()) {
                continue;
            }
            if let Some(pt) = query.pub_type
                && p.pub_type != pt
            {
                continue;
            }
            collected.push(p);
        }

        has_more = raw_len >= PAGE_SIZE && next_cursor.is_some() && next_cursor != cursor;
        cursor = next_cursor;
        if !has_more
            || (!wot_filter && query.pub_type.is_none())
            || collected.len() >= WOT_MIN_RESULTS
        {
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

const CATALOG_TYPES: &[(Option<PublicationType>, &str)] = &[
    (None, "All"),
    (Some(PublicationType::Book), "Books"),
    (Some(PublicationType::Documentation), "Documentation"),
    (Some(PublicationType::Academic), "Academic"),
    (Some(PublicationType::Magazine), "Magazines"),
    (Some(PublicationType::Illustrated), "Illustrated"),
    (Some(PublicationType::Blog), "Blogs"),
];

/// Publications home route (`/publications`).
#[component]
pub fn PublicationsHome() -> Element {
    let nav = use_navigator();
    let mut active_lens = use_signal(|| LibraryLens::Global);
    let mut selected_type = use_signal(|| None::<PublicationType>);
    let mut selected_topic = use_signal(|| None::<String>);
    let mut view_mode = use_signal(|| ViewMode::Grid);
    let mut wot_only = use_signal(|| false);

    // Inline debounced search (combining NIP-50 + `book::` macro detection).
    let mut search_query = use_signal(String::new);
    let mut search_results = use_signal(|| None::<Vec<PublicationIndex>>);
    let mut searching = use_signal(|| false);
    let search_guard = use_stale_guard();

    // Hydrate the user's NKBIP-04 Bookshelf in the background once signed in so card
    // shelf buttons reflect saved state immediately.
    use_effect(move || {
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_ready = *USER_RELAYS_APPLIED.read();
        if has_signer && relays_ready && !*directory_store::DIRECTORY_STORE_INITIALIZED.peek() {
            spawn(async move {
                let _ = directory_store::fetch_user_bookshelf().await;
            });
        }
    });

    let _wot_ver = *wot_store::WOT_VERSION.read();
    let wot_active = wot_store::is_wot_active();
    let cur_lens = *active_lens.read();
    let cur_type = *selected_type.read();
    let cur_topic = selected_topic.read().clone();
    let cur_wot_only = *wot_only.read();

    let query_key = PublicationsQuery {
        lens: cur_lens,
        pub_type: cur_type,
        topic: cur_topic.clone(),
        wot_only: cur_wot_only && wot_active && cur_lens == LibraryLens::Global,
    };

    let feed = use_paginated_feed(
        query_key,
        || {
            let has_signer = *nostr_client::HAS_SIGNER.read();
            let relays_applied = *USER_RELAYS_APPLIED.read();
            !(has_signer && !relays_applied)
        },
        fetch_publications_feed_page,
        |p: &PublicationIndex| (p.event.pubkey, p.d_tag.clone()),
    );

    let new_items = use_new_feed_items_typed(
        &feed,
        Some(LiveSubscriptionFilter::Global(
            Filter::new().kind(Kind::Custom(KIND_INDEX)),
        )),
        (cur_lens, cur_type, cur_topic.clone(), cur_wot_only && wot_active),
        |p: &PublicationIndex| (p.event.pubkey, p.d_tag.clone()),
        |ev: &Event| (ev.pubkey, ev.tags.identifier().unwrap_or_default().to_string()),
        move |ev: &Event| {
            ev.kind == Kind::Custom(KIND_INDEX) && !is_likely_future(ev.created_at)
        },
    );

    // Debounced search (300ms) with `book::` macro detection.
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
            match publication_store::search_publications(&trimmed, 50).await {
                Ok(results) => {
                    if !search_guard.is_stale(token) {
                        search_results.set(Some(results));
                        searching.set(false);
                    }
                }
                Err(e) => {
                    log::error!("Publication search failed: {e}");
                    if !search_guard.is_stale(token) {
                        searching.set(false);
                    }
                }
            }
        });
    });

    // Trending `#topic` chips computed from loaded feed items.
    let trending_topics = use_memo(move || {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for p in feed.items.read().iter() {
            for t in &p.topics {
                let norm = t.trim().to_lowercase();
                if !norm.is_empty() && norm.len() <= 28 {
                    *counts.entry(norm).or_insert(0) += 1;
                }
            }
        }
        let mut list: Vec<(String, usize)> = counts.into_iter().collect();
        list.sort_compact_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        list.truncate(12);
        list
    });

    let is_authenticated = auth_store::is_authenticated();
    let is_searching = search_results.read().is_some();
    let trimmed_query = search_query.read().trim().to_string();
    let detected_book_ref = extract_book_wikilinks(&trimmed_query).into_iter().next();
    let shelf_dir = directory_store::BOOKSHELF_DIRECTORY.read().clone();

    let handle_keydown = move |e: KeyboardEvent| {
        if e.key() == Key::Enter {
            let q = search_query.read().trim().to_string();
            if let Some(bref) = extract_book_wikilinks(&q).into_iter().next() {
                nav.push(Route::PublicationSearch {
                    query: bref.to_query_string(),
                });
            }
        }
    };

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            // 52px frosted sticky header — Dedicated Library Chrome (no header `+ Create`)
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center gap-2 sm:gap-3",
                    MobileMenuAvatarTrigger {}
                    div { class: "flex items-center gap-2 shrink-0",
                        BookOpenIcon { class: "w-5 h-5 text-primary hidden sm:block".to_string() }
                        h1 { class: "nb-font-editorial text-lg font-bold tracking-tight text-foreground",
                            "Publications"
                        }
                    }

                    // Inline search (NIP-50 + `book::` macro detection)
                    div { class: "relative flex-1 max-w-md",
                        SearchIcon { class: "absolute left-3 top-1/2 -translate-y-1/2 w-4 h-4 text-muted-foreground pointer-events-none".to_string() }
                        input {
                            r#type: "search",
                            class: "w-full h-9 pl-9 pr-8 rounded-full bg-muted/60 border border-border/60 text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            placeholder: "Search books or book::genesis 2:4…",
                            value: "{search_query}",
                            oninput: move |e| search_query.set(e.value()),
                            onkeydown: handle_keydown,
                        }
                        if !search_query.read().is_empty() {
                            button {
                                r#type: "button",
                                aria_label: "Clear search",
                                class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-0.5 rounded-full text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| {
                                    search_query.set(String::new());
                                    search_results.set(None);
                                    searching.set(false);
                                },
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }

                    div { class: "flex items-center gap-1.5 shrink-0 ml-auto",
                        Link {
                            to: Route::CitationsHome {},
                            title: "NKBIP-03 Citations Library",
                            class: "hidden md:inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition",
                            BookmarkIcon { class: "w-3.5 h-3.5".to_string() }
                            "Citations"
                        }
                        if cur_lens == LibraryLens::Global {
                            WotTogglePill {
                                active: *wot_only.read(),
                                on_toggle: move |_| {
                                    let cur = *wot_only.peek();
                                    wot_only.set(!cur);
                                },
                            }
                        }
                        div { class: "hidden sm:flex items-center border border-border/70 rounded-full p-0.5 bg-muted/40",
                            button {
                                r#type: "button",
                                title: "Grid view",
                                class: if *view_mode.read() == ViewMode::Grid {
                                    "p-1.5 rounded-full bg-background text-foreground shadow-xs cursor-pointer"
                                } else {
                                    "p-1.5 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| view_mode.set(ViewMode::Grid),
                                GridIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                            button {
                                r#type: "button",
                                title: "List view",
                                class: if *view_mode.read() == ViewMode::List {
                                    "p-1.5 rounded-full bg-background text-foreground shadow-xs cursor-pointer"
                                } else {
                                    "p-1.5 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| view_mode.set(ViewMode::List),
                                ListIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                        div { class: "lg:hidden",
                            PublishQueueIndicator {}
                        }
                    }
                }

                // Row 2: Underline lenses (`Following | Global | Bookshelf | My Publications`)
                div { class: "px-3 sm:px-4 flex items-center gap-1 border-t border-border/50 overflow-x-auto scrollbar-hide",
                    for lens in [
                        LibraryLens::Following,
                        LibraryLens::Global,
                        LibraryLens::Bookshelf,
                        LibraryLens::MyPublications,
                    ] {
                        {
                            let active = cur_lens == lens;
                            rsx! {
                                button {
                                    key: "{lens.label()}",
                                    r#type: "button",
                                    class: if active {
                                        "px-3 py-2.5 text-xs sm:text-sm font-semibold text-foreground border-b-2 border-primary whitespace-nowrap transition cursor-pointer"
                                    } else {
                                        "px-3 py-2.5 text-xs sm:text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent whitespace-nowrap transition cursor-pointer"
                                    },
                                    onclick: move |_| active_lens.set(lens),
                                    "{lens.label()}"
                                }
                            }
                        }
                    }
                }

                // Row 3: Catalog type pills + trending `#topic` pills
                div { class: "px-3 sm:px-4 py-2 border-t border-border/40 flex items-center gap-1.5 overflow-x-auto scrollbar-hide",
                    for (ptype, label) in CATALOG_TYPES.iter().copied() {
                        {
                            let active = cur_type == ptype;
                            rsx! {
                                button {
                                    key: "type-{label}",
                                    r#type: "button",
                                    class: if active {
                                        "px-3 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground whitespace-nowrap shrink-0 cursor-pointer"
                                    } else {
                                        "px-3 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent whitespace-nowrap shrink-0 transition cursor-pointer"
                                    },
                                    onclick: move |_| selected_type.set(ptype),
                                    "{label}"
                                }
                            }
                        }
                    }
                    if !trending_topics.read().is_empty() {
                        div { class: "w-px h-4 bg-border/70 mx-1 shrink-0" }
                        for (topic, _cnt) in trending_topics.read().iter() {
                            {
                                let is_sel = cur_topic.as_deref() == Some(topic.as_str());
                                let t_click = topic.clone();
                                rsx! {
                                    button {
                                        key: "topic-{topic}",
                                        r#type: "button",
                                        class: if is_sel {
                                            "px-2.5 py-1 rounded-full text-xs font-semibold bg-blue-500/15 text-blue-600 dark:text-blue-400 border border-blue-500/30 whitespace-nowrap shrink-0 cursor-pointer"
                                        } else {
                                            "px-2.5 py-1 rounded-full text-xs font-medium bg-muted/40 text-muted-foreground hover:text-foreground hover:bg-accent whitespace-nowrap shrink-0 transition cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            if is_sel {
                                                selected_topic.set(None);
                                            } else {
                                                selected_topic.set(Some(t_click.clone()));
                                            }
                                        },
                                        "#{topic}"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "max-w-6xl mx-auto px-4 py-5 space-y-5",
                // Structured `book::` macro quick-jump banner
                if let Some(ref bref) = detected_book_ref {
                    div { class: "rounded-2xl bg-primary/8 border border-primary/25 px-4 py-3 flex items-center justify-between gap-3 flex-wrap",
                        div { class: "flex items-center gap-2 text-sm min-w-0",
                            BookOpenIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                            span { class: "font-medium text-foreground truncate",
                                "NKBIP-08 Reference: {bref.display_text()}"
                            }
                        }
                        Link {
                            to: Route::PublicationSearch {
                                query: bref.to_query_string(),
                            },
                            class: "px-3.5 py-1.5 rounded-full bg-primary text-primary-foreground text-xs font-medium hover:bg-primary/90 transition shrink-0",
                            "Search Books & Sections →"
                        }
                    }
                }

                // Active NKBIP-04 Bookshelf banner
                if cur_lens == LibraryLens::Bookshelf && !is_searching {
                    if let Some(ref shelf) = shelf_dir {
                        div { class: "rounded-2xl bg-card border border-border/60 p-4 flex items-center justify-between gap-3 flex-wrap",
                            div { class: "flex items-center gap-3 min-w-0",
                                div { class: "w-10 h-10 rounded-xl bg-primary/12 text-primary flex items-center justify-center shrink-0",
                                    FolderIcon { class: "w-5 h-5".to_string() }
                                }
                                div { class: "min-w-0",
                                    h2 { class: "text-sm font-semibold text-foreground truncate",
                                        "{shelf.display_name()}"
                                    }
                                    p { class: "text-xs text-muted-foreground",
                                        "NKBIP-04 directory (`/{shelf.d_tag}`) · {shelf.entries.len()} saved entries"
                                    }
                                }
                            }
                            if !shelf.naddr.is_empty() {
                                Link {
                                    to: Route::AddressViewer { address: shelf.naddr.clone() },
                                    class: "px-3 py-1.5 rounded-full text-xs font-medium border border-border hover:bg-accent transition",
                                    "Inspect Directory"
                                }
                            }
                        }
                    }
                }

                if is_searching {
                    {
                        let hits = search_results.read().clone().unwrap_or_default();
                        rsx! {
                            div { class: "space-y-4",
                                div { class: "flex items-center justify-between text-xs text-muted-foreground",
                                    span {
                                        if *searching.read() {
                                            "Searching publications…"
                                        } else {
                                            "Found {hits.len()} publication(s) for \"{trimmed_query}\""
                                        }
                                    }
                                    div { class: "flex items-center gap-3",
                                        Link {
                                            to: Route::PublicationSearch { query: trimmed_query.clone() },
                                            class: "text-primary hover:underline font-medium",
                                            "Search sections too →"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "text-muted-foreground hover:text-foreground cursor-pointer",
                                            onclick: move |_| {
                                                search_query.set(String::new());
                                                search_results.set(None);
                                            },
                                            "Clear"
                                        }
                                    }
                                }
                                if hits.is_empty() && !*searching.read() {
                                    div { class: "py-14 text-center space-y-2 rounded-2xl border border-dashed border-border",
                                        BookOpenIcon { class: "w-10 h-10 mx-auto text-muted-foreground/60".to_string() }
                                        p { class: "text-sm font-medium text-foreground", "No matching publications" }
                                        p { class: "text-xs text-muted-foreground", "Try another title, topic, or `book::` reference." }
                                    }
                                } else {
                                    PublicationGrid {
                                        publications: hits,
                                        loading: *searching.read(),
                                    }
                                }
                            }
                        }
                    }
                } else {
                    if cur_lens == LibraryLens::Global {
                        NewItemsNotice {
                            count: *new_items.count.read(),
                            singular: "publication",
                            plural: "publications",
                            sticky_top_class: None,
                            on_show: move |_| new_items.show.call(()),
                        }
                    }

                    if let Some(ref err) = *feed.error.read() {
                        div { class: "rounded-2xl bg-destructive/10 border border-destructive/25 p-5 flex items-center justify-between gap-3 text-sm text-destructive",
                            span { "Error loading publications: {err}" }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-full bg-destructive text-destructive-foreground text-xs font-medium cursor-pointer shrink-0",
                                onclick: move |_| feed.refresh.call(()),
                                "Retry"
                            }
                        }
                    } else if *feed.loading.read() && feed.items.read().is_empty() {
                        div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                            for i in 0..6 {
                                PublicationCardSkeleton { key: "init-skel-{i}" }
                            }
                        }
                    } else if feed.items.read().is_empty() {
                        div { class: "flex flex-col items-center justify-center py-16 text-center space-y-4",
                            div { class: "nb-orb-surface w-14 h-14 rounded-2xl flex items-center justify-center text-primary",
                                BookOpenIcon { class: "w-7 h-7".to_string() }
                            }
                            div { class: "space-y-1 max-w-md",
                                h2 { class: "text-lg font-semibold text-foreground",
                                    match cur_lens {
                                        LibraryLens::Bookshelf => if is_authenticated {
                                            "Your Bookshelf is Empty"
                                        } else {
                                            "Sign In to View Your Bookshelf"
                                        },
                                        LibraryLens::MyPublications => if is_authenticated {
                                            "No Publications Yet"
                                        } else {
                                            "Sign In to View Your Publications"
                                        },
                                        LibraryLens::Following => "No Publications from Followed Authors",
                                        LibraryLens::Global => "No Publications Found",
                                    }
                                }
                                p { class: "text-sm text-muted-foreground",
                                    match cur_lens {
                                        LibraryLens::Bookshelf => "Use the bookmark button on any publication to save it into your NKBIP-04 bookshelf (`my-book-collection`).",
                                        _ => "Compile structured books, documentation, or magazines as NKBIP-01 kind 30040/30041 publications.",
                                    }
                                }
                            }
                            if is_authenticated && cur_lens != LibraryLens::Bookshelf {
                                Link {
                                    class: "inline-flex items-center gap-2 px-4 py-2 bg-primary text-primary-foreground rounded-full text-sm font-medium hover:bg-primary/90 transition",
                                    to: Route::PublicationNew { edit: None },
                                    PenSquareIcon { class: "w-4 h-4".to_string() }
                                    "Create Publication"
                                }
                            }
                        }
                    } else {
                        {
                            let items = feed.items.read().clone();
                            rsx! {
                                if *view_mode.read() == ViewMode::Grid {
                                    PublicationGrid {
                                        publications: items,
                                        loading: false,
                                    }
                                } else {
                                    div { class: "space-y-3",
                                        for publication in items.iter() {
                                            PublicationCardCompact {
                                                key: "{publication.a_tag}",
                                                publication: publication.clone(),
                                            }
                                        }
                                    }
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
                                        div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4 w-full",
                                            for i in 0..3 {
                                                PublicationCardSkeleton { key: "more-skel-{i}" }
                                            }
                                        }
                                    } else if !*feed.has_more.read() {
                                        p { class: "text-xs text-muted-foreground", "End of publications" }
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
