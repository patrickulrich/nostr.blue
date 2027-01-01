use nostrblue_protocol::CompactSortExt;
use crate::components::composer::{
    ComposerCard, ComposerDraftBadge, ComposerField, ComposerShell, ComposerTagChips,
    ComposerWidth, NostrOptionsCaps, NostrOptionsState, NostrPublishOptionsBar,
};
use crate::components::icons::{
    BookOpenIcon, CloudIcon, CompassIcon, ExternalLinkIcon, FileTextIcon, InfoIcon, PenSquareIcon,
    RefreshIcon, SearchIcon, SpinnerIcon, TrashIcon, XIcon,
};
use crate::components::{
    CustomNipCard, LoadMoreNotice, MarkdownEditor, Modal, ModalSize, NipCardSkeleton,
    PublishQueueIndicator, SupportedSpecCard, WotTogglePill,
};
use crate::hooks::{
    use_mute_block_cache, use_paginated_feed, use_stale_guard, FeedPage, Paint,
};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::stores::content::draft_store;
use crate::stores::content::local_draft_store::{Draft, LocalDraftStore};
use crate::stores::relay::{self, USER_RELAYS_APPLIED};
use crate::stores::social::wot_store;
use crate::stores::{auth_store, nostr_client};
use crate::utils::nips_registry::registry::{self, SpecType, NKBIP_CATALOG};
use dioxus::prelude::*;
use nostr::event::Event;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Tab selection for the Protocol Docs page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DocsTab {
    OurSpecs,
    CommunityNips,
}

impl DocsTab {
    const fn label(self) -> &'static str {
        match self {
            DocsTab::OurSpecs => "Our Specs",
            DocsTab::CommunityNips => "Community NIPs",
        }
    }
}

const ALL_TABS: [DocsTab; 2] = [DocsTab::OurSpecs, DocsTab::CommunityNips];

/// Filter chip for the "Our Specs" grid.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SpecFilter {
    All,
    ByType(SpecType),
}

impl SpecFilter {
    const fn label(self) -> &'static str {
        match self {
            SpecFilter::All => "All",
            SpecFilter::ByType(t) => t.label_plural(),
        }
    }

    fn count(self) -> usize {
        match self {
            SpecFilter::All => registry::all().len(),
            SpecFilter::ByType(t) => registry::all().iter().filter(|s| s.spec_type == t).count(),
        }
    }
}

const FILTER_CHIPS: &[SpecFilter] = &[
    SpecFilter::All,
    SpecFilter::ByType(SpecType::Nip),
    SpecFilter::ByType(SpecType::Nbip),
    SpecFilter::ByType(SpecType::Community),
    SpecFilter::ByType(SpecType::Nut),
    SpecFilter::ByType(SpecType::Bud),
    SpecFilter::ByType(SpecType::Nkbip),
    SpecFilter::ByType(SpecType::Dip),
    SpecFilter::ByType(SpecType::Market),
];

#[derive(Clone, PartialEq, Eq)]
struct CustomNipsQuery {
    enabled: bool,
    wot_only: bool,
}

const CUSTOM_NIPS_PAGE_SIZE: usize = 50;
const WOT_MAX_SPARSE_PAGES: usize = 4;
const WOT_MIN_RESULTS: usize = 10;

async fn fetch_custom_nips_page(
    query: CustomNipsQuery,
    until: Option<u64>,
    _paint: Paint<Event>,
) -> Result<FeedPage<Event>, String> {
    if !query.enabled {
        return Ok(FeedPage::ending_at(Vec::new(), |e: &Event| e.created_at.as_secs(), Some(false)));
    }
    let wot_filter_active = query.wot_only && wot_store::is_wot_active();
    let mut cursor = until;
    let mut collected: Vec<Event> = Vec::new();
    let mut seen_coords: HashSet<(nostr::key::PublicKey, String)> = HashSet::new();
    let mut has_more = false;
    let max_rounds = if wot_filter_active {
        WOT_MAX_SPARSE_PAGES
    } else {
        1
    };

    for _ in 0..max_rounds {
        let raw_events = nostr_client::fetch_custom_nips(CUSTOM_NIPS_PAGE_SIZE, cursor).await?;
        let raw_len = raw_events.len();
        let next_cursor = raw_events
            .iter()
            .map(|e| e.created_at.as_secs())
            .min()
            .map(|t| t.saturating_sub(1));

        let mut progressed = false;
        for ev in raw_events {
            let d = ev.tags.identifier().unwrap_or_default().to_string();
            if d.trim().is_empty() {
                continue;
            }
            if !seen_coords.insert((ev.pubkey, d)) {
                continue;
            }
            if wot_filter_active && !wot_store::is_known_or_trusted(&ev.pubkey.to_hex()) {
                continue;
            }
            collected.push(ev);
            progressed = true;
        }

        has_more = raw_len >= CUSTOM_NIPS_PAGE_SIZE && next_cursor.is_some() && next_cursor != cursor;
        cursor = next_cursor;

        if !has_more || !wot_filter_active || collected.len() >= WOT_MIN_RESULTS || (!progressed && raw_len < CUSTOM_NIPS_PAGE_SIZE) {
            break;
        }
    }

    collected.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));
    Ok(FeedPage {
        items: collected,
        next: cursor,
        more: Some(has_more),
        keep_painted: false,
    })
}

/// Protocol Docs home page — displays `nostr.blue`'s supported specs and live Community NIPs.
#[component]
pub fn NipsHome() -> Element {
    let mut active_tab = use_signal(|| DocsTab::OurSpecs);
    let mut active_filter = use_signal(|| SpecFilter::All);
    let mut search_query = use_signal(String::new);
    let mut wot_only = use_signal(|| false);

    // Custom-tab NIP-50 + relay search state.
    let mut search_results = use_signal(Vec::<Event>::new);
    let mut search_loading = use_signal(|| false);
    let mut is_searching = use_signal(|| false);
    let search_guard = use_stale_guard();

    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let _wot_ver = *wot_store::WOT_VERSION.read();
    let wot_active = wot_store::is_wot_active();
    let current_tab = *active_tab.read();
    let current_filter = *active_filter.read();
    let current_wot_only = *wot_only.read();

    let feed_query = CustomNipsQuery {
        enabled: current_tab == DocsTab::CommunityNips,
        wot_only: current_wot_only && wot_active,
    };

    let feed = use_paginated_feed(
        feed_query,
        || {
            let has_signer = *nostr_client::HAS_SIGNER.read();
            let relays_applied = *USER_RELAYS_APPLIED.read();
            !(has_signer && !relays_applied)
        },
        fetch_custom_nips_page,
        |event: &Event| {
            (
                event.pubkey,
                event.tags.identifier().unwrap_or_default().to_string(),
            )
        },
    );

    // Re-attach sentinel observer when toggling search view on the Community NIPs tab.
    use_effect(move || {
        let _ = *is_searching.read();
        feed.list_generation.bump();
    });

    // Debounced relay search when on the Community NIPs tab.
    use_effect(move || {
        let query = search_query.read().clone();
        if *active_tab.read() != DocsTab::CommunityNips {
            is_searching.set(false);
            search_loading.set(false);
            return;
        }
        let trimmed = query.trim().to_string();
        if trimmed.is_empty() {
            is_searching.set(false);
            search_loading.set(false);
            search_results.set(Vec::new());
            return;
        }
        if trimmed.len() < 2 {
            return;
        }
        is_searching.set(true);
        search_loading.set(true);
        let token = search_guard.bump();
        spawn(async move {
            crate::platform::timer::sleep_ms(300).await;
            if search_guard.is_stale(token) {
                return;
            }
            match nostr_client::search_custom_nips(&trimmed, 50).await {
                Ok(events) => {
                    if !search_guard.is_stale(token) {
                        search_results.set(events);
                    }
                }
                Err(e) => {
                    log::error!("Failed to search custom NIPs: {}", e);
                    if !search_guard.is_stale(token) {
                        search_results.set(Vec::new());
                    }
                }
            }
            if !search_guard.is_stale(token) {
                search_loading.set(false);
            }
        });
    });

    // Our Specs: filter the registry by active family chip + title/number/badge/kind-number query.
    let filtered_specs = use_memo(move || {
        let filter = *active_filter.read();
        let query = search_query.read().trim().to_lowercase();
        registry::all()
            .iter()
            .copied()
            .filter(|s| match filter {
                SpecFilter::All => true,
                SpecFilter::ByType(t) => s.spec_type == t,
            })
            .filter(|s| {
                if query.is_empty() {
                    return true;
                }
                let kinds_match = s
                    .kinds
                    .is_some_and(|k| k.to_lowercase().contains(&query));
                let status_match = (query == "legacy" && s.is_legacy())
                    || (query == "draft" && s.is_draft())
                    || (query == "live" && s.live_naddr().is_some());
                s.title.to_lowercase().contains(&query)
                    || s.number.to_lowercase().contains(&query)
                    || s.spec_type.label().to_lowercase().contains(&query)
                    || s.spec_type.label_plural().to_lowercase().contains(&query)
                    || s.badge().to_lowercase().contains(&query)
                    || kinds_match
                    || status_match
            })
            .collect::<Vec<_>>()
    });

    // Deduplicated Community NIPs list (newest revision per coordinate).
    let custom_items = use_memo(move || {
        let raw = feed.items.read();
        let mut by_coord: HashMap<(nostr::key::PublicKey, String), Event> = HashMap::new();
        for ev in raw.iter() {
            let d = ev.tags.identifier().unwrap_or_default().to_string();
            let key = (ev.pubkey, d);
            match by_coord.get(&key) {
                Some(existing) if existing.created_at >= ev.created_at => {}
                _ => {
                    by_coord.insert(key, ev.clone());
                }
            }
        }
        let mut list: Vec<Event> = by_coord.into_values().collect();
        list.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));
        list
    });

    let reference_only_nkbips: Vec<_> = NKBIP_CATALOG.iter().filter(|e| !e.supported).collect();
    let total_specs = registry::all().len();
    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            // 52px frosted sticky header + underline tab bar (Section 8A)
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center gap-2.5",
                    div { class: "lg:hidden shrink-0",
                        MobileMenuAvatarTrigger {}
                    }
                    h1 { class: "nb-font-editorial text-lg sm:text-xl font-bold tracking-tight text-foreground shrink-0",
                        "Protocol Docs"
                    }
                    div { class: "flex-1 max-w-md ml-auto relative",
                        SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                        input {
                            r#type: "text",
                            placeholder: match current_tab {
                                DocsTab::OurSpecs => "Search specs, titles, or kinds (e.g. 30818)...",
                                DocsTab::CommunityNips => "Search community NIPs on relays...",
                            },
                            class: "w-full h-9 pl-9 pr-8 bg-muted/60 rounded-full border border-border/60 text-sm text-foreground placeholder:text-muted-foreground focus:border-primary/60 focus:bg-background focus:outline-hidden transition",
                            value: "{search_query}",
                            oninput: move |e| search_query.set(e.value()),
                        }
                        if !search_query.read().is_empty() {
                            button {
                                r#type: "button",
                                aria_label: "Clear search",
                                class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-0.5 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer",
                                onclick: move |_| search_query.set(String::new()),
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                    if current_tab == DocsTab::CommunityNips {
                        WotTogglePill {
                            active: current_wot_only && wot_active,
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
                // Row 2: Underline tab bar
                nav { class: "px-3 sm:px-4 flex items-center gap-6 border-t border-border/40",
                    for tab in ALL_TABS {
                        button {
                            key: "{tab.label()}",
                            r#type: "button",
                            class: if current_tab == tab {
                                "py-2.5 text-sm font-semibold text-foreground border-b-2 border-primary transition inline-flex items-center gap-1.5 cursor-pointer"
                            } else {
                                "py-2.5 text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent transition inline-flex items-center gap-1.5 cursor-pointer"
                            },
                            onclick: move |_| {
                                active_tab.set(tab);
                                search_query.set(String::new());
                            },
                            span { "{tab.label()}" }
                            if tab == DocsTab::OurSpecs {
                                span { class: "px-1.5 py-0.5 rounded-full text-[11px] font-mono bg-muted text-muted-foreground",
                                    "{total_specs}"
                                }
                            }
                        }
                    }
                }
            }

            div { class: "max-w-7xl mx-auto px-3 sm:px-4 py-4 space-y-4",
                match current_tab {
                    DocsTab::OurSpecs => {
                        let specs = filtered_specs();
                        rsx! {
                            // 9-chip horizontal scrollable pill rail with per-family counts
                            div { class: "flex items-center gap-2 overflow-x-auto scrollbar-hide pb-1",
                                for (idx, chip) in FILTER_CHIPS.iter().enumerate() {
                                    button {
                                        key: "chip-{idx}",
                                        r#type: "button",
                                        class: if current_filter == *chip {
                                            "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-blue-500 text-white text-xs sm:text-sm font-medium transition whitespace-nowrap shrink-0 cursor-pointer shadow-xs"
                                        } else {
                                            "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent text-xs sm:text-sm font-medium transition whitespace-nowrap shrink-0 cursor-pointer"
                                        },
                                        onclick: move |_| active_filter.set(*chip),
                                        span { "{chip.label()}" }
                                        span {
                                            class: if current_filter == *chip {
                                                "text-[11px] font-mono opacity-85"
                                            } else {
                                                "text-[11px] font-mono text-muted-foreground/80"
                                            },
                                            "{chip.count()}"
                                        }
                                    }
                                }
                            }

                            // NBIP series info banner
                            if current_filter == SpecFilter::ByType(SpecType::Nbip) {
                                div { class: "rounded-2xl bg-blue-500/8 border border-blue-500/25 p-4 flex items-start gap-3",
                                    InfoIcon { class: "w-5 h-5 text-blue-600 dark:text-blue-400 shrink-0 mt-0.5".to_string() }
                                    div { class: "space-y-1 text-sm",
                                        p { class: "font-semibold text-foreground",
                                            "NBIPs — Nostr Blue Improvement Possibilities"
                                        }
                                        p { class: "text-muted-foreground leading-relaxed",
                                            "Open protocol specs and backward-compatible extensions pioneered by nostr.blue where no official upstream NIP exists yet. Dual-hosted in this repository and optionally published as live kind 30817 events."
                                        }
                                    }
                                }
                            }

                            // NKBIP series callout banner + direct in-app links to reference-only NKBIP-05 & NKBIP-07
                            if current_filter == SpecFilter::ByType(SpecType::Nkbip) {
                                div { class: "rounded-2xl bg-amber-500/8 border border-amber-500/25 p-4 flex items-start gap-3",
                                    BookOpenIcon { class: "w-5 h-5 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5".to_string() }
                                    div { class: "space-y-2 text-sm flex-1",
                                        p { class: "font-semibold text-foreground",
                                            "NKBIPs live natively on Nostr (kinds 30817 & 30818)"
                                        }
                                        p { class: "text-muted-foreground leading-relaxed",
                                            "Six NKBIPs power nostr.blue's Publications, Citations, Bookshelves, MIME detection, Book Wikilinks, and Vector Embeddings. Two additional specs in the series are reference-only (not yet implemented) and open directly from relays:"
                                        }
                                        div { class: "flex flex-wrap gap-2 pt-0.5",
                                            for entry in reference_only_nkbips.iter() {
                                                Link {
                                                    key: "ref-nkbip-{entry.number}",
                                                    to: crate::route_paths::address(entry.naddr),
                                                    class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-xs font-medium bg-background/80 border border-border/70 text-foreground hover:border-primary/50 hover:text-primary transition",
                                                    span { class: "font-mono font-semibold text-amber-700 dark:text-amber-300",
                                                        "NKBIP-{entry.number}"
                                                    }
                                                    span { "{entry.title}" }
                                                    span { class: "font-mono text-[11px] text-muted-foreground",
                                                        "({entry.defines})"
                                                    }
                                                    ExternalLinkIcon { class: "w-3 h-3 text-muted-foreground".to_string() }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            if specs.is_empty() {
                                NipsEmptyState {
                                    title: "No Matching Specifications",
                                    description: "Try searching by spec number (e.g. NIP-54), event kind (e.g. 30818, 31926), or clear your family filter.",
                                    show_clear: !search_query.read().is_empty() || current_filter != SpecFilter::All,
                                    on_clear: move |_| {
                                        search_query.set(String::new());
                                        active_filter.set(SpecFilter::All);
                                    },
                                }
                            } else {
                                div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-3.5",
                                    for spec in specs.iter() {
                                        SupportedSpecCard {
                                            key: "{spec.route_id()}",
                                            spec: *spec,
                                        }
                                    }
                                }
                            }
                        }
                    }
                    DocsTab::CommunityNips => {
                        if let Some(err) = feed.error.read().as_ref() {
                            rsx! {
                                div { class: "rounded-2xl bg-destructive/10 border border-destructive/30 p-4 flex items-center justify-between gap-3 text-sm text-destructive",
                                    span { "Could not load community NIPs: {err}" }
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 rounded-lg bg-destructive text-destructive-foreground text-xs font-medium cursor-pointer shrink-0",
                                        onclick: move |_| feed.refresh.call(()),
                                        "Retry"
                                    }
                                }
                            }
                        } else if *is_searching.read() {
                            rsx! {
                                div { class: "space-y-4",
                                    div { class: "flex items-center justify-between",
                                        h2 { class: "text-sm font-semibold text-foreground",
                                            "Relay Search Results"
                                        }
                                        if *search_loading.read() {
                                            span { class: "text-xs text-muted-foreground animate-pulse",
                                                "Searching relays..."
                                            }
                                        }
                                    }
                                    if *search_loading.read() && search_results.read().is_empty() {
                                        div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-3.5",
                                            for i in 0..6 {
                                                NipCardSkeleton { key: "search-sk-{i}" }
                                            }
                                        }
                                    } else if search_results.read().is_empty() {
                                        NipsEmptyState {
                                            title: "No Community NIPs Found",
                                            description: "No kind 30817 proposals matched that query across connected and knowledge-base relays.",
                                            show_clear: true,
                                            on_clear: move |_| search_query.set(String::new()),
                                        }
                                    } else {
                                        div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-3.5",
                                            for event in search_results.read().iter() {
                                                CustomNipCard {
                                                    key: "{event.id}",
                                                    event: event.clone(),
                                                    cached_muted_posts: cached_muted_posts.read().clone(),
                                                    cached_blocked_users: cached_blocked_users.read().clone(),
                                                    cached_muted_words: cached_muted_words.read().clone(),
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            let items = custom_items();
                            let initial_loading = !*feed.ready.read()
                                || (*feed.loading.read() && items.is_empty());
                            rsx! {
                                if initial_loading {
                                    div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-3.5",
                                        for i in 0..6 {
                                            NipCardSkeleton { key: "init-sk-{i}" }
                                        }
                                    }
                                } else if items.is_empty() {
                                    if current_wot_only && wot_active {
                                        div { class: "text-center py-14 px-4 space-y-4",
                                            div { class: "nb-orb-surface w-14 h-14 mx-auto rounded-2xl flex items-center justify-center text-primary",
                                                CompassIcon { class: "w-7 h-7".to_string() }
                                            }
                                            div { class: "space-y-1 max-w-md mx-auto",
                                                h3 { class: "text-base font-semibold text-foreground",
                                                    "No Community NIPs in Your Web of Trust"
                                                }
                                                p { class: "text-sm text-muted-foreground",
                                                    "Nobody in your extended follow graph has published a kind 30817 proposal in recent pages."
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "inline-flex items-center gap-2 px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition cursor-pointer",
                                                onclick: move |_| wot_only.set(false),
                                                "Show all Community NIPs"
                                            }
                                        }
                                    } else {
                                        div { class: "text-center py-14 px-4 space-y-4",
                                            div { class: "nb-orb-surface w-14 h-14 mx-auto rounded-2xl flex items-center justify-center text-primary",
                                                BookOpenIcon { class: "w-7 h-7".to_string() }
                                            }
                                            div { class: "space-y-1 max-w-md mx-auto",
                                                h3 { class: "text-base font-semibold text-foreground",
                                                    "No Community NIPs Loaded Yet"
                                                }
                                                p { class: "text-sm text-muted-foreground",
                                                    "Publish a kind 30817 specification to propose a new Nostr event kind or extension."
                                                }
                                            }
                                            if is_authenticated {
                                                Link {
                                                    to: crate::route_paths::nip_new(None),
                                                    class: "inline-flex items-center gap-2 px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition",
                                                    PenSquareIcon { class: "w-4 h-4".to_string() }
                                                    "Propose a NIP"
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-3.5",
                                        for event in items.iter() {
                                            CustomNipCard {
                                                key: "{event.id}",
                                                event: event.clone(),
                                                cached_muted_posts: cached_muted_posts.read().clone(),
                                                cached_blocked_users: cached_blocked_users.read().clone(),
                                                cached_muted_words: cached_muted_words.read().clone(),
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
                                            div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-3.5 w-full",
                                                for i in 0..3 {
                                                    NipCardSkeleton { key: "more-sk-{i}" }
                                                }
                                            }
                                        } else if !*feed.has_more.read() {
                                            p { class: "text-xs text-muted-foreground",
                                                "End of community NIPs"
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

#[component]
fn NipsEmptyState(
    title: &'static str,
    description: &'static str,
    show_clear: bool,
    on_clear: EventHandler<()>,
) -> Element {
    rsx! {
        div { class: "text-center py-14 px-4 space-y-4",
            div { class: "nb-orb-surface w-14 h-14 mx-auto rounded-2xl flex items-center justify-center text-muted-foreground",
                SearchIcon { class: "w-6 h-6".to_string() }
            }
            div { class: "space-y-1 max-w-md mx-auto",
                h3 { class: "text-base font-semibold text-foreground", "{title}" }
                p { class: "text-sm text-muted-foreground", "{description}" }
            }
            if show_clear {
                button {
                    r#type: "button",
                    class: "px-4 py-1.5 rounded-full bg-muted text-foreground hover:bg-accent text-xs font-medium transition cursor-pointer",
                    onclick: move |_| on_clear.call(()),
                    "Reset filters"
                }
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct NipLocalDraft {
    title: String,
    identifier: String,
    content: String,
    related_kinds: Vec<String>,
    saved_at: u64,
}

impl NipLocalDraft {
    fn fingerprint(&self) -> u64 {
        let rk = self.related_kinds.join(",");
        crate::hooks::calculate_multi_hash(&[&self.title, &self.identifier, &self.content, &rk])
    }
}

impl Draft for NipLocalDraft {
    fn saved_at(&self) -> u64 {
        self.saved_at
    }
}

#[derive(Clone, Debug, PartialEq)]
struct NipCloudDraft {
    identifier: String,
    title: String,
    content: String,
    related_kinds: Vec<String>,
    updated_at: u64,
}

fn parse_nip_cloud_draft(d_tag: &str, json: &str, updated_at: u64) -> Option<NipCloudDraft> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let content = value
        .get("content")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let created_at = value
        .get("created_at")
        .and_then(|v| v.as_u64())
        .unwrap_or(updated_at);
    let mut identifier = String::new();
    let mut title = String::new();
    let mut related_kinds = Vec::new();
    if let Some(tags) = value.get("tags").and_then(|v| v.as_array()) {
        for tag in tags {
            if let Some(arr) = tag.as_array()
                && arr.len() >= 2
            {
                let key = arr[0].as_str().unwrap_or("");
                let val = arr[1].as_str().unwrap_or("");
                match key {
                    "d" => identifier = val.to_string(),
                    "title" => title = val.to_string(),
                    "k" if !val.trim().is_empty() => related_kinds.push(val.to_string()),
                    _ => {}
                }
            }
        }
    }
    if identifier.is_empty() {
        identifier = d_tag.to_string();
    }
    Some(NipCloudDraft {
        identifier,
        title,
        content,
        related_kinds,
        updated_at: updated_at.max(created_at),
    })
}

const NIP_DRAFT_STORE: LocalDraftStore<NipLocalDraft> = LocalDraftStore::new("nip_draft");

#[derive(Clone, Debug, PartialEq, Eq)]
struct NipComposerSession {
    pubkey: Option<String>,
    has_signer: bool,
    session_gen: u64,
}

fn nip_draft_account_key(pubkey: Option<&str>) -> String {
    pubkey
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "anon".to_string())
}

fn should_reset_nip_composer_on_session_change(
    prev: &NipComposerSession,
    next: &NipComposerSession,
) -> bool {
    let pubkey_changed = match (&prev.pubkey, &next.pubkey) {
        (Some(a), Some(b)) => !a.eq_ignore_ascii_case(b),
        (None, None) => false,
        _ => true,
    };
    let signer_detached = prev.has_signer && !next.has_signer;
    let session_bumped = prev.session_gen != next.session_gen;
    pubkey_changed || signer_detached || session_bumped
}

/// Create or edit a custom NIP (`kind 30817`).
#[component]
pub fn NipNew(#[props(default)] edit: Option<String>) -> Element {
    let navigator = navigator();
    let is_editing = edit.as_ref().is_some_and(|e| !e.trim().is_empty());
    let draft_scope = edit
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("new")
        .to_string();

    let mut title = use_signal(String::new);
    let mut identifier = use_signal(String::new);
    let mut content = use_signal(String::new);
    let mut related_kinds = use_signal(Vec::<String>::new);
    let options = use_signal(NostrOptionsState::default);
    let mut is_publishing = use_signal(|| false);
    let mut is_saving_draft = use_signal(|| false);
    let mut draft_badge = use_signal(|| None::<ComposerDraftBadge>);
    let mut error = use_signal(|| None::<String>);
    let mut hydrated = use_signal(|| false);
    let mut pending_local_draft = use_signal(|| None::<NipLocalDraft>);
    let mut remote_baseline_hash = use_signal(|| None::<u64>);
    let mut cloud_drafts = use_signal(Vec::<NipCloudDraft>::new);
    let mut loading_cloud_drafts = use_signal(|| false);
    let mut show_cloud_drafts = use_signal(|| false);
    let mut active_cloud_draft_id = use_signal(|| None::<String>);
    let cloud_drafts_guard = use_stale_guard();
    let edit_stale = use_stale_guard();
    let mut last_session = use_signal(|| NipComposerSession {
        pubkey: auth_store::AUTH_STATE.peek().pubkey.clone(),
        has_signer: *nostr_client::HAS_SIGNER.peek(),
        session_gen: auth_store::session_generation(),
    });

    // Reset all decrypted NIP-37 drafts, local draft prompts, and editor fields on
    // logout, signer detach, or in-place account switch so Account A's drafts never
    // leak into Account B or overwrite Account A's LocalDraftStore slot.
    use_effect(move || {
        let next = NipComposerSession {
            pubkey: auth_store::AUTH_STATE.read().pubkey.clone(),
            has_signer: *nostr_client::HAS_SIGNER.read(),
            session_gen: auth_store::session_generation(),
        };
        let prev = last_session.peek().clone();
        if prev == next {
            return;
        }
        last_session.set(next.clone());
        if should_reset_nip_composer_on_session_change(&prev, &next) {
            cloud_drafts_guard.bump();
            edit_stale.bump();
            cloud_drafts.set(Vec::new());
            loading_cloud_drafts.set(false);
            show_cloud_drafts.set(false);
            active_cloud_draft_id.set(None);
            pending_local_draft.set(None);
            remote_baseline_hash.set(None);
            draft_badge.set(None);
            error.set(None);
            title.set(String::new());
            identifier.set(String::new());
            content.set(String::new());
            related_kinds.set(Vec::new());
            hydrated.set(false);
        }
    });

    // Load NIP-37 custom NIP cloud drafts (`kind 31234`, `k = "30817"`) once signer & relays are ready.
    let refresh_cloud_drafts = move || {
        if !*nostr_client::HAS_SIGNER.peek() {
            return;
        }
        let mut loading_cloud_drafts = loading_cloud_drafts;
        let mut cloud_drafts = cloud_drafts;
        let session_gen = auth_store::session_generation();
        let token = cloud_drafts_guard.bump();
        loading_cloud_drafts.set(true);
        spawn(async move {
            match draft_store::load_generic_drafts(nostr_client::KIND_CUSTOM_NIP).await {
                Ok(raw) => {
                    if cloud_drafts_guard.is_stale(token)
                        || !auth_store::session_current(session_gen)
                        || !*nostr_client::HAS_SIGNER.peek()
                    {
                        return;
                    }
                    let mut parsed: Vec<NipCloudDraft> = raw
                        .into_iter()
                        .filter_map(|(d_tag, json, ts)| parse_nip_cloud_draft(&d_tag, &json, ts))
                        .collect();
                    parsed.sort_compact_by(|a, b| b.updated_at.cmp(&a.updated_at));
                    cloud_drafts.set(parsed);
                }
                Err(e) => {
                    log::warn!("Failed to load custom NIP cloud drafts: {e}");
                }
            }
            if !cloud_drafts_guard.is_stale(token) && auth_store::session_current(session_gen) {
                loading_cloud_drafts.set(false);
            }
        });
    };

    use_effect(move || {
        let _pubkey = auth_store::AUTH_STATE.read().pubkey.clone();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_ready = *USER_RELAYS_APPLIED.read();
        if !has_signer {
            cloud_drafts_guard.bump();
            cloud_drafts.set(Vec::new());
            active_cloud_draft_id.set(None);
            show_cloud_drafts.set(false);
            loading_cloud_drafts.set(false);
            return;
        }
        if !relays_ready {
            return;
        }
        refresh_cloud_drafts();
    });

    // Restore local autosave draft (for new NIPs) or hydrate an existing kind 30817 event (`?edit=<naddr>`).
    let edit_for_effect = edit.clone();
    let scope_for_restore = draft_scope.clone();
    use_effect(move || {
        let current_acc = nip_draft_account_key(auth_store::AUTH_STATE.read().pubkey.as_deref());
        if *hydrated.read() {
            return;
        }
        if let Some(ref edit_naddr) = edit_for_effect
            && !edit_naddr.trim().is_empty()
        {
            if !*nostr_client::CLIENT_INITIALIZED.read() {
                return;
            }
            let addr = edit_naddr.clone();
            let acc = current_acc;
            let scope = scope_for_restore.clone();
            let session_gen = auth_store::session_generation();
            let token = edit_stale.bump();
            spawn(async move {
                // Read any crash-saved local draft BEFORE hydration finishes so autosave
                // can never overwrite it with initial/remote state.
                let saved_local = NIP_DRAFT_STORE.read(&[&acc, &scope]);
                match nostr_client::fetch_custom_nip_by_naddr(&addr).await {
                    Ok(Some(ev)) => {
                        if edit_stale.is_stale(token) || !auth_store::session_current(session_gen) {
                            return;
                        }
                        let remote_title = ev
                            .tags
                            .iter()
                            .find(|t| t.kind() == "title")
                            .and_then(|t| t.content())
                            .unwrap_or("")
                            .to_string();
                        let remote_id = ev.tags.identifier().unwrap_or_default();
                        let remote_content = ev.content.clone();
                        let kinds: Vec<String> = ev
                            .tags
                            .iter()
                            .filter(|t| t.kind() == "k")
                            .filter_map(|t| t.content().map(str::to_string))
                            .collect();
                        let remote_fp = NipLocalDraft {
                            title: remote_title.clone(),
                            identifier: remote_id.clone(),
                            content: remote_content.clone(),
                            related_kinds: kinds.clone(),
                            saved_at: 0,
                        }
                        .fingerprint();
                        remote_baseline_hash.set(Some(remote_fp));

                        if !remote_title.is_empty() {
                            title.set(remote_title);
                        }
                        if !remote_id.is_empty() {
                            identifier.set(remote_id);
                        }
                        content.set(remote_content);
                        related_kinds.set(kinds);
                        if let Some(saved) = saved_local
                            && (!saved.title.trim().is_empty() || !saved.content.trim().is_empty())
                            && saved.fingerprint() != remote_fp
                        {
                            pending_local_draft.set(Some(saved));
                        }
                        hydrated.set(true);
                    }
                    Ok(None) => {
                        if !edit_stale.is_stale(token) && auth_store::session_current(session_gen) {
                            error.set(Some("Could not find the existing NIP to edit.".to_string()));
                            if let Some(saved) = saved_local {
                                pending_local_draft.set(Some(saved));
                            }
                            hydrated.set(true);
                        }
                    }
                    Err(e) => {
                        if !edit_stale.is_stale(token) && auth_store::session_current(session_gen) {
                            error.set(Some(format!("Failed to load existing NIP: {e}")));
                            if let Some(saved) = saved_local {
                                pending_local_draft.set(Some(saved));
                            }
                            hydrated.set(true);
                        }
                    }
                }
            });
            return;
        }

        if let Some(saved) = NIP_DRAFT_STORE.read(&[&current_acc, &scope_for_restore]) {
            title.set(saved.title);
            identifier.set(saved.identifier);
            content.set(saved.content);
            related_kinds.set(saved.related_kinds);
            draft_badge.set(Some(ComposerDraftBadge::Saved("Local draft".to_string())));
        }
        hydrated.set(true);
    });

    // Crash-safe local autosave whenever form fields change (after initial hydration & no pending restore prompt).
    let scope_for_autosave = draft_scope.clone();
    use_effect(move || {
        let current_acc = nip_draft_account_key(auth_store::AUTH_STATE.read().pubkey.as_deref());
        let is_hydrated = *hydrated.read();
        let has_pending_prompt = pending_local_draft.read().is_some();
        let t = title.read().clone();
        let id = identifier.read().clone();
        let c = content.read().clone();
        let rk = related_kinds.read().clone();
        let baseline = *remote_baseline_hash.read();
        if !is_hydrated || has_pending_prompt {
            return;
        }
        if t.trim().is_empty() && id.trim().is_empty() && c.trim().is_empty() && rk.is_empty() {
            NIP_DRAFT_STORE.clear(&[&current_acc, &scope_for_autosave]);
            return;
        }
        let snapshot = NipLocalDraft {
            title: t,
            identifier: id,
            content: c,
            related_kinds: rk,
            saved_at: crate::platform::timestamp::now_secs(),
        };
        if baseline.is_some_and(|h| h == snapshot.fingerprint()) {
            return;
        }
        NIP_DRAFT_STORE.save(&[&current_acc, &scope_for_autosave], &snapshot);
    });

    let content_hash = use_memo(move || {
        let t = title.read();
        let id = identifier.read();
        let c = content.read();
        let rk = related_kinds.read().join(",");
        crate::hooks::calculate_multi_hash(&[&t, &id, &c, &rk])
    });
    let unsaved = crate::hooks::use_unsaved_changes(content_hash);

    let auto_generate_id = move |_| {
        if is_editing || !identifier.peek().trim().is_empty() {
            return;
        }
        let t = title.read().clone();
        let slug = t
            .to_lowercase()
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '-' })
            .collect::<String>()
            .split('-')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        identifier.set(slug);
    };

    let can_publish = use_memo(move || {
        !title.read().trim().is_empty()
            && !identifier.read().trim().is_empty()
            && !content.read().trim().is_empty()
            && !*is_publishing.read()
    });

    // Save encrypted NIP-37 cloud draft (`kind 31234` targeting `kind 30817`).
    let handle_save_nip37_draft = move |_| {
        if *is_saving_draft.peek() {
            return;
        }
        let t = title.peek().trim().to_string();
        let id = {
            let cur = identifier.peek().trim().to_string();
            if cur.is_empty() {
                format!("nip-draft-{}", crate::platform::timestamp::now_secs())
            } else {
                cur
            }
        };
        let c = content.peek().clone();
        let rk = related_kinds.peek().clone();
        if t.is_empty() && c.trim().is_empty() {
            return;
        }
        let session_gen = auth_store::session_generation();
        is_saving_draft.set(true);
        draft_badge.set(Some(ComposerDraftBadge::Saving));
        spawn(async move {
            let pubkey = auth_store::get_pubkey().unwrap_or_default();
            let now = crate::platform::timestamp::now_secs();
            let mut tags = vec![
                vec!["d".to_string(), id.clone()],
                vec!["title".to_string(), t.clone()],
            ];
            for k in &rk {
                if let Ok(num) = k.trim().parse::<u32>() {
                    tags.push(vec!["k".to_string(), num.to_string()]);
                }
            }
            let payload = serde_json::json!({
                "kind": nostr_client::KIND_CUSTOM_NIP,
                "pubkey": pubkey,
                "created_at": now,
                "content": &c,
                "tags": tags,
            });
            match draft_store::save_generic_draft(
                nostr_client::KIND_CUSTOM_NIP,
                &id,
                &payload.to_string(),
            )
            .await
            {
                Ok(_) => {
                    if !auth_store::session_current(session_gen) {
                        is_saving_draft.set(false);
                        return;
                    }
                    active_cloud_draft_id.set(Some(id.clone()));
                    let saved_entry = NipCloudDraft {
                        identifier: id.clone(),
                        title: t,
                        content: c,
                        related_kinds: rk,
                        updated_at: now,
                    };
                    let mut list = cloud_drafts.write();
                    list.retain(|d| d.identifier != id);
                    list.insert(0, saved_entry);
                    drop(list);
                    draft_badge.set(Some(ComposerDraftBadge::Saved("NIP-37 synced".to_string())));
                }
                Err(e) => {
                    if auth_store::session_current(session_gen) {
                        error.set(Some(format!("Could not sync NIP-37 draft: {e}")));
                        draft_badge.set(Some(ComposerDraftBadge::Dirty));
                    }
                }
            }
            is_saving_draft.set(false);
        });
    };

    let scope_for_publish = draft_scope.clone();
    let handle_publish = use_callback(move |_: ()| {
        if !*can_publish.peek() {
            return;
        }
        let title_val = title.read().clone();
        let identifier_val = identifier.read().clone();
        let content_val = content.read().clone();
        let parsed_kinds: Vec<u32> = related_kinds
            .read()
            .iter()
            .filter_map(|s| s.trim().trim_start_matches('#').parse::<u32>().ok())
            .collect();
        let publish_opts = options.read().to_publish_options();
        let acc = nip_draft_account_key(auth_store::get_pubkey().as_deref());
        let session_gen = auth_store::session_generation();
        let scope = scope_for_publish.clone();

        is_publishing.set(true);
        error.set(None);
        spawn(async move {
            match nostr_client::publish_custom_nip_with_event(
                title_val,
                content_val,
                identifier_val.clone(),
                parsed_kinds,
                Some(publish_opts),
            )
            .await
            {
                Ok((_result, event)) => {
                    NIP_DRAFT_STORE.clear(&[&acc, &scope]);
                    if auth_store::session_current(session_gen) {
                        let cloud_id_opt = active_cloud_draft_id.peek().clone();
                        if let Some(cloud_id) = cloud_id_opt {
                            let _ = draft_store::delete_generic_draft(
                                nostr_client::KIND_CUSTOM_NIP,
                                &cloud_id,
                            )
                            .await;
                        }
                        unsaved.mark_saved(*content_hash.peek());
                        is_publishing.set(false);
                        let write_relays: Vec<String> = relay::nip65::get_write_relays()
                            .into_iter()
                            .take(3)
                            .collect();
                        if let Ok(naddr) = nostr_client::generate_custom_nip_naddr(
                            &event.pubkey,
                            &identifier_val,
                            write_relays,
                        ) {
                            navigator.push(crate::route_paths::address(&(naddr)));
                            return;
                        }
                        navigator.push(crate::route_paths::nips_home());
                    } else {
                        is_publishing.set(false);
                    }
                }
                Err(e) => {
                    log::error!("Failed to publish custom NIP: {}", e);
                    error.set(Some(e));
                    is_publishing.set(false);
                }
            }
        });
    });

    let preview_tags = use_memo(move || {
        let mut tags = Vec::new();
        let id = identifier.read();
        if !id.trim().is_empty() {
            tags.push(vec!["d".to_string(), id.trim().to_string()]);
        }
        let t = title.read();
        if !t.trim().is_empty() {
            tags.push(vec!["title".to_string(), t.trim().to_string()]);
            tags.push(vec![
                "alt".to_string(),
                format!("Custom NIP proposal: {}", t.trim()),
            ]);
        }
        for k in related_kinds.read().iter() {
            if let Ok(num) = k.trim().trim_start_matches('#').parse::<u32>() {
                tags.push(vec!["k".to_string(), num.to_string()]);
            }
        }
        tags
    });

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::FileTextIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::FileTextIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-indigo-500"),
            title: if is_editing { "Edit Custom NIP".to_string() } else { "Create Custom NIP".to_string() },
            subtitle: Some("Kind 30817 · NIPs on Nostr specification".to_string()),
            width: ComposerWidth::Studio,
            back_route: Some(crate::route_paths::nips_home().into()),
            submit_label: if is_editing { "Update NIP".to_string() } else { "Publish NIP".to_string() },
            submitting_label: "Publishing…".to_string(),
            can_submit: *can_publish.read(),
            is_submitting: *is_publishing.read(),
            on_submit: handle_publish,
            draft_badge: draft_badge.read().clone(),
            header_actions: Some(rsx! {
                if *nostr_client::HAS_SIGNER.read() {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-muted/70 text-foreground hover:bg-accent transition cursor-pointer",
                        title: "Load or manage encrypted NIP-37 cloud drafts",
                        onclick: move |_| show_cloud_drafts.set(true),
                        CloudIcon { class: "w-3.5 h-3.5".to_string() }
                        span { class: "hidden sm:inline",
                            {
                                let count = cloud_drafts.read().len();
                                if count > 0 {
                                    format!("Drafts ({count})")
                                } else {
                                    "Drafts".to_string()
                                }
                            }
                        }
                    }
                }
                button {
                    r#type: "button",
                    disabled: *is_saving_draft.read() || (title.read().trim().is_empty() && content.read().trim().is_empty()),
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-muted/70 text-foreground hover:bg-accent disabled:opacity-50 transition cursor-pointer",
                    onclick: handle_save_nip37_draft,
                    FileTextIcon { class: "w-3.5 h-3.5".to_string() }
                    span { class: "hidden sm:inline", "Save Draft" }
                }
            }),
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            if let Some(saved_draft) = pending_local_draft.read().clone() {
                {
                    let scope_discard = draft_scope.clone();
                    let draft_to_apply = saved_draft.clone();
                    rsx! {
                        div { class: "rounded-2xl bg-amber-500/10 border border-amber-500/30 px-4 py-3 flex flex-wrap items-center justify-between gap-3 text-sm",
                            div { class: "space-y-0.5 min-w-0",
                                p { class: "font-semibold text-foreground", "Unsaved local autosave found" }
                                p { class: "text-xs text-muted-foreground",
                                    "You have newer unsaved specification edits stored locally for this NIP."
                                }
                            }
                            div { class: "flex items-center gap-2 shrink-0",
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 rounded-lg text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                    onclick: move |_| {
                                        title.set(draft_to_apply.title.clone());
                                        identifier.set(draft_to_apply.identifier.clone());
                                        content.set(draft_to_apply.content.clone());
                                        related_kinds.set(draft_to_apply.related_kinds.clone());
                                        pending_local_draft.set(None);
                                        draft_badge.set(Some(ComposerDraftBadge::Saved("Local draft restored".to_string())));
                                    },
                                    "Restore Draft"
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 rounded-lg text-xs font-medium border border-border hover:bg-accent transition cursor-pointer",
                                    onclick: move |_| {
                                        let acc_discard =
                                            nip_draft_account_key(auth_store::get_pubkey().as_deref());
                                        NIP_DRAFT_STORE.clear(&[&acc_discard, &scope_discard]);
                                        pending_local_draft.set(None);
                                        draft_badge.set(None);
                                    },
                                    "Discard"
                                }
                            }
                        }
                    }
                }
            }

            ComposerCard {
                title: Some("NIP Metadata".to_string()),

                ComposerField { label: "Title".to_string(), required: true,
                    input {
                        r#type: "text",
                        placeholder: "e.g., Gaming Events Protocol",
                        class: "w-full px-3.5 py-2.5 bg-background rounded-xl border border-border text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition",
                        value: "{title}",
                        oninput: move |e| title.set(e.value()),
                        onblur: auto_generate_id,
                    }
                }

                div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                    ComposerField {
                        label: "Identifier (d-tag)".to_string(),
                        required: true,
                        helper: Some(if is_editing {
                            "Keep the same d-tag to replace your published revision in place.".to_string()
                        } else {
                            "Unique kebab-case slug (auto-generated from title).".to_string()
                        }),
                        input {
                            r#type: "text",
                            placeholder: "e.g., gaming-events",
                            class: "w-full px-3.5 py-2.5 bg-background rounded-xl border border-border text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition font-mono",
                            value: "{identifier}",
                            oninput: move |e| identifier.set(e.value()),
                        }
                    }

                    ComposerField {
                        label: "Related Event Kinds (k tags)".to_string(),
                        helper: Some("Numeric kind IDs defined or extended by this spec.".to_string()),
                        ComposerTagChips {
                            tags: related_kinds,
                            placeholder: "Type kind number and press Enter (e.g. 30100)…".to_string(),
                            suggestions: vec![
                                "30000".to_string(),
                                "30078".to_string(),
                                "30817".to_string(),
                                "30818".to_string(),
                            ],
                        }
                    }
                }
            }

            ComposerCard {
                title: Some("Specification Body".to_string()),
                ComposerField { label: "Content (Markdown or AsciiDoc)".to_string(), required: true,
                    MarkdownEditor {
                        content,
                        placeholder: "Write your specification in Markdown...",
                        min_height: 400,
                    }
                }
            }

            NostrPublishOptionsBar {
                state: options,
                caps: NostrOptionsCaps::CODE,
                event_kind: nostr_client::KIND_CUSTOM_NIP,
                preview_tags: preview_tags(),
            }

            if *show_cloud_drafts.read() {
                Modal {
                    open: show_cloud_drafts,
                    title: Some("Custom NIP Cloud Drafts (NIP-37)".to_string()),
                    size: Some(ModalSize::Lg),
                    on_close: move |_| show_cloud_drafts.set(false),
                    div { class: "space-y-4 p-4",
                        div { class: "flex items-center justify-between gap-2",
                            p { class: "text-xs text-muted-foreground",
                                "Encrypted drafts stored on your private relays (kind 31234 · target 30817)."
                            }
                            button {
                                r#type: "button",
                                disabled: *loading_cloud_drafts.read(),
                                class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg text-xs font-medium border border-border hover:bg-accent disabled:opacity-50 transition cursor-pointer shrink-0",
                                onclick: move |_| refresh_cloud_drafts(),
                                if *loading_cloud_drafts.read() {
                                    SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                } else {
                                    RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                                "Refresh"
                            }
                        }

                        if *loading_cloud_drafts.read() && cloud_drafts.read().is_empty() {
                            div { class: "py-10 flex items-center justify-center gap-2 text-sm text-muted-foreground",
                                SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                                "Loading cloud drafts…"
                            }
                        } else if cloud_drafts.read().is_empty() {
                            div { class: "py-10 text-center text-sm text-muted-foreground border border-dashed border-border rounded-xl",
                                "No saved NIP cloud drafts found."
                            }
                        } else {
                            div { class: "space-y-2 max-h-80 overflow-y-auto scrollbar-styled",
                                for draft in cloud_drafts.read().clone() {
                                    {
                                        let draft_load = draft.clone();
                                        let del_id = draft.identifier.clone();
                                        let display_title = if draft.title.trim().is_empty() {
                                            "Untitled NIP Draft".to_string()
                                        } else {
                                            draft.title.clone()
                                        };
                                        let snippet: String = draft.content.chars().take(120).collect();
                                        rsx! {
                                            div {
                                                key: "{draft.identifier}",
                                                class: "rounded-xl border border-border bg-card p-3 flex items-start justify-between gap-3",
                                                div { class: "min-w-0 flex-1 space-y-1",
                                                    div { class: "flex items-center gap-2",
                                                        span { class: "text-sm font-semibold text-foreground truncate", "{display_title}" }
                                                        span { class: "text-[11px] font-mono text-muted-foreground truncate", "{draft.identifier}" }
                                                    }
                                                    if !snippet.trim().is_empty() {
                                                        p { class: "text-xs text-muted-foreground line-clamp-2", "{snippet}" }
                                                    }
                                                }
                                                div { class: "flex items-center gap-1.5 shrink-0",
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2.5 py-1 rounded-lg text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            pending_local_draft.set(None);
                                                            title.set(draft_load.title.clone());
                                                            identifier.set(draft_load.identifier.clone());
                                                            content.set(draft_load.content.clone());
                                                            related_kinds.set(draft_load.related_kinds.clone());
                                                            active_cloud_draft_id.set(Some(draft_load.identifier.clone()));
                                                            draft_badge.set(Some(ComposerDraftBadge::Saved("Cloud draft loaded".to_string())));
                                                            show_cloud_drafts.set(false);
                                                        },
                                                        "Load"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        title: "Delete cloud draft",
                                                        aria_label: "Delete cloud draft",
                                                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            let id_to_delete = del_id.clone();
                                                            let session_gen = auth_store::session_generation();
                                                            spawn(async move {
                                                                match draft_store::delete_generic_draft(
                                                                    nostr_client::KIND_CUSTOM_NIP,
                                                                    &id_to_delete,
                                                                )
                                                                .await
                                                                {
                                                                    Ok(()) => {
                                                                        if !auth_store::session_current(session_gen) {
                                                                            return;
                                                                        }
                                                                        cloud_drafts.write().retain(|d| d.identifier != id_to_delete);
                                                                        if active_cloud_draft_id.peek().as_deref() == Some(id_to_delete.as_str()) {
                                                                            active_cloud_draft_id.set(None);
                                                                        }
                                                                    }
                                                                    Err(e) => {
                                                                        if auth_store::session_current(session_gen) {
                                                                            error.set(Some(format!("Failed to delete cloud draft: {e}")));
                                                                        }
                                                                    }
                                                                }
                                                            });
                                                        },
                                                        TrashIcon { class: "w-3.5 h-3.5".to_string() }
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nip_composer_session_reset_on_logout_and_account_switch() {
        let acct_a = NipComposerSession {
            pubkey: Some("cccc".repeat(16)),
            has_signer: true,
            session_gen: 1,
        };
        let acct_a_cold = NipComposerSession {
            pubkey: Some("cccc".repeat(16)),
            has_signer: false,
            session_gen: 1,
        };
        let logged_out = NipComposerSession {
            pubkey: None,
            has_signer: false,
            session_gen: 2,
        };
        let acct_b = NipComposerSession {
            pubkey: Some("dddd".repeat(16)),
            has_signer: true,
            session_gen: 2,
        };

        assert!(!should_reset_nip_composer_on_session_change(&acct_a_cold, &acct_a));
        assert!(should_reset_nip_composer_on_session_change(&acct_a, &logged_out));
        assert!(should_reset_nip_composer_on_session_change(&acct_a, &acct_a_cold));
        assert!(should_reset_nip_composer_on_session_change(&acct_a, &acct_b));
        assert_eq!(nip_draft_account_key(None), "anon");
        assert_ne!(
            nip_draft_account_key(acct_a.pubkey.as_deref()),
            nip_draft_account_key(acct_b.pubkey.as_deref())
        );
    }
}
