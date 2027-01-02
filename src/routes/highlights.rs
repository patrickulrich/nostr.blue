//! Highlights Social Reading Hub (`/highlights`, NIP-84 Kind 9802).
//!
//! Features:
//! - Unified `52px` frosted header (`has_custom_mobile_header`, zero redundant page `+` button)
//! - Scope switcher (`Following | Global | Mine`), `WotTogglePill` on open feeds, inline search
//! - Source-type filter pills (`All | Articles | Wiki & Books | Web | Notes | Scripture`),
//!   `"With Notes"` commentary toggle, NIP-32 ribbon color filter swatches, and active URL/`#tag` chips
//! - Dual view mode: chronological **Stream** vs **By Source** grouped reading digests
//! - Viewport-batched engagement (`use_viewport_engagement_observer` + `spawn_coalesced_count_flush`)
use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    BookClosedIcon, BookIcon, ChevronDownIcon, ChevronUpIcon, ExternalLinkIcon, FileTextIcon,
    GlobeIcon, HighlighterIcon, LayersIcon, ListIcon, MessageCircleIcon, RefreshIcon, SearchIcon,
    XIcon,
};
use crate::components::{
    ClientInitializing, HighlightCard, HighlightCardSkeleton, LoadMoreNotice, NewItemsNotice,
    PublishQueueIndicator, UserAvatar, WotTogglePill,
};
use crate::hooks::use_viewport_engagement::{
    spawn_coalesced_count_flush, use_viewport_engagement_observer,
};
use crate::hooks::{
    use_new_feed_items_typed, use_paginated_feed, use_stale_guard, FeedPage,
    LiveSubscriptionFilter, Paint,
};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::social::wot_store;
use crate::stores::{auth_store, nostr_client, profiles};
use crate::utils::nip84::{self, Highlight, HighlightColor, HighlightSource};
use crate::utils::nips::nip19_urls::note_route_id_with_kind;
use crate::utils::{is_valid_http_url, truncate_pubkey};
use dioxus::prelude::*;
use nostr::event::{Event, EventId};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostrblue_protocol::nip84_display::{
    clean_tracking_params, singular_kind_label, site_from_url, title_from_slug, title_from_url,
    HighlightSourceBucket, Nip73ExternalWork,
};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

const PAGE_SIZE: usize = 35;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HighlightsScope {
    Following,
    Global,
    Mine,
}

impl HighlightsScope {
    fn label(self) -> &'static str {
        match self {
            Self::Following => "Following",
            Self::Global => "Global",
            Self::Mine => "Mine",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HighlightsViewMode {
    Stream,
    BySource,
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct HighlightsQueryKey {
    scope: HighlightsScope,
    source_filter: Option<String>,
    tag_filter: Option<String>,
    refresh_nonce: u64,
}

fn highlights_page(highlights: Vec<Highlight>) -> FeedPage<Highlight> {
    FeedPage::sized(
        highlights,
        |h: &Highlight| h.created_at.saturating_sub(1),
        PAGE_SIZE,
    )
}

#[component]
pub fn Highlights(source: Option<String>, tag: Option<String>) -> Element {
    let nav = navigator();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let initial_signed_in = *nostr_client::HAS_SIGNER.peek()
        || auth_store::AUTH_STATE.peek().is_authenticated;

    let mut requested_scope = use_signal(move || {
        if initial_signed_in {
            HighlightsScope::Following
        } else {
            HighlightsScope::Global
        }
    });
    let mut effective_scope = use_signal(move || {
        if initial_signed_in {
            HighlightsScope::Following
        } else {
            HighlightsScope::Global
        }
    });
    let mut wot_only = use_signal(|| false);
    let mut view_mode = use_signal(|| HighlightsViewMode::Stream);
    let mut source_bucket = use_signal(|| HighlightSourceBucket::All);
    let mut commentary_only = use_signal(|| false);
    let mut selected_color = use_signal(|| None::<HighlightColor>);
    let mut show_search = use_signal(|| false);
    let mut search_query = use_signal(String::new);
    let mut deleted_ids = use_signal(HashSet::<String>::new);
    let refresh_nonce = use_stale_guard();
    let followed: Signal<Option<Vec<PublicKey>>> = use_signal(|| None);

    // Viewport engagement observer so reaction/reply/zap counts hydrate lazily as cards scroll in.
    let pending_counts: Signal<Vec<EventId>> = use_signal(Vec::new);
    let flush_nonce = use_stale_guard();
    let container_id = use_hook(|| format!("highlights-feed-{}", uuid::Uuid::new_v4()));
    let _observer =
        use_viewport_engagement_observer(Some(container_id.clone()), pending_counts, flush_nonce);
    let flush_track = flush_nonce.track();
    use_effect(use_reactive(&flush_track, move |nonce| {
        spawn_coalesced_count_flush(nonce, flush_nonce, pending_counts, 20);
    }));

    let query_key = HighlightsQueryKey {
        scope: *requested_scope.read(),
        source_filter: source.clone().filter(|s| !s.trim().is_empty()),
        tag_filter: tag.clone().filter(|s| !s.trim().is_empty()),
        refresh_nonce: refresh_nonce.track(),
    };

    let feed = use_paginated_feed(
        query_key,
        || true,
        move |key: HighlightsQueryKey, until: Option<u64>, paint: Paint<Highlight>| {
            let mut effective_scope = effective_scope;
            let mut followed = followed;
            async move {
                // Dedicated source URL filter query
                if let Some(ref src_url) = key.source_filter {
                    if until.is_some() {
                        return Ok(highlights_page(Vec::new()));
                    }
                    let items = nip84::fetch_highlights_for_source(
                        &HighlightSource::Url(src_url.clone()),
                        &[],
                        80,
                    )
                    .await?;
                    paint.if_current(|| effective_scope.set(HighlightsScope::Global));
                    return Ok(FeedPage::ending_at(
                        items,
                        |h: &Highlight| h.created_at,
                        Some(false),
                    ));
                }

                // Dedicated #hashtag filter query
                if let Some(ref tag_str) = key.tag_filter {
                    let items = fetch_highlights_by_hashtag(tag_str, PAGE_SIZE, until).await?;
                    if until.is_none() {
                        paint.if_current(|| effective_scope.set(HighlightsScope::Global));
                    }
                    return Ok(highlights_page(items));
                }

                match key.scope {
                    HighlightsScope::Global => {
                        let page = highlights_page(
                            nip84::fetch_global_highlights(PAGE_SIZE, until).await?,
                        );
                        if until.is_none() {
                            paint.if_current(|| effective_scope.set(HighlightsScope::Global));
                        }
                        Ok(page)
                    }
                    HighlightsScope::Mine => {
                        let Some(pk_hex) = auth_store::get_pubkey() else {
                            return Ok(FeedPage::ending_at(
                                Vec::new(),
                                |h: &Highlight| h.created_at,
                                Some(false),
                            ));
                        };
                        let pk = PublicKey::parse(&pk_hex).map_err(|e| e.to_string())?;
                        let page = highlights_page(
                            nip84::fetch_my_highlights(pk, PAGE_SIZE, until).await?,
                        );
                        if until.is_none() {
                            paint.if_current(|| effective_scope.set(HighlightsScope::Mine));
                        }
                        Ok(page)
                    }
                    HighlightsScope::Following => {
                        let mut resolved_followed: Option<Vec<PublicKey>> = None;
                        match load_following_highlights(until, &mut resolved_followed).await {
                            Ok((highlights, true)) if until.is_none() => {
                                paint.if_current(|| {
                                    followed.set(None);
                                    effective_scope.set(HighlightsScope::Global);
                                });
                                Ok(highlights_page(highlights))
                            }
                            Ok((_, true)) => Ok(highlights_page(Vec::new())),
                            Ok((highlights, false)) => {
                                if until.is_none() {
                                    paint.if_current(|| {
                                        if let Some(authors) = resolved_followed {
                                            followed.set(Some(authors));
                                        }
                                        effective_scope.set(HighlightsScope::Following);
                                    });
                                }
                                Ok(highlights_page(highlights))
                            }
                            Err(e) => Err(e),
                        }
                    }
                }
            }
        },
        |highlight: &Highlight| highlight.event.id,
    );

    let active_scope = *effective_scope.read();
    let live_filter = if source.is_some() || tag.is_some() {
        None
    } else {
        match active_scope {
            HighlightsScope::Following => match followed.read().as_ref() {
                Some(authors) if !authors.is_empty() => Some(LiveSubscriptionFilter::Following {
                    base: Filter::new().kind(nip84::highlight_kind()),
                    authors: authors.clone(),
                }),
                _ => None,
            },
            HighlightsScope::Global => Some(LiveSubscriptionFilter::Global(
                Filter::new().kind(nip84::highlight_kind()),
            )),
            HighlightsScope::Mine => auth_store::get_pubkey()
                .and_then(|pk| PublicKey::parse(&pk).ok())
                .map(|pk| LiveSubscriptionFilter::Following {
                    base: Filter::new().kind(nip84::highlight_kind()),
                    authors: vec![pk],
                }),
        }
    };

    let new_items = use_new_feed_items_typed(
        &feed,
        live_filter,
        active_scope,
        |h: &Highlight| h.event.id,
        |e: &Event| e.id,
        move |event: &Event| {
            if event.kind != nip84::highlight_kind() {
                return false;
            }
            match *effective_scope.peek() {
                HighlightsScope::Following => followed
                    .peek()
                    .as_ref()
                    .is_some_and(|authors| authors.contains(&event.pubkey)),
                HighlightsScope::Mine => auth_store::get_pubkey()
                    .is_some_and(|me| me.eq_ignore_ascii_case(&event.pubkey.to_hex())),
                HighlightsScope::Global => true,
            }
        },
    );

    // Reactive WoT version + client-side filtering (pre-filter cursors remain intact in `feed`).
    let _wot_ver = *wot_store::WOT_VERSION.read();
    let wot_active = wot_store::is_wot_active();
    let is_open_scope = active_scope == HighlightsScope::Global || source.is_some() || tag.is_some();
    let apply_wot_filter = is_open_scope && *wot_only.read() && wot_active;
    let cur_bucket = *source_bucket.read();
    let cur_commentary = *commentary_only.read();
    let cur_color = *selected_color.read();
    let cur_search = search_query.read().trim().to_ascii_lowercase();
    let deleted_snap = deleted_ids.read();

    let visible_highlights: Rc<Vec<Highlight>> = {
        let my_pk = auth_store::get_pubkey();
        let all = feed.items.read();
        let filtered: Vec<Highlight> = all
            .iter()
            .filter(|h| !deleted_snap.contains(&h.event.id.to_hex()))
            .filter(|h| {
                if !apply_wot_filter {
                    return true;
                }
                my_pk
                    .as_deref()
                    .is_some_and(|me| me.eq_ignore_ascii_case(&h.pubkey))
                    || wot_store::is_known_or_trusted(&h.pubkey)
            })
            .filter(|h| {
                cur_bucket == HighlightSourceBucket::All || nip84::source_bucket(h) == cur_bucket
            })
            .filter(|h| {
                !cur_commentary
                    || h.comment
                        .as_deref()
                        .is_some_and(|c| !c.trim().is_empty())
            })
            .filter(|h| cur_color.is_none_or(|c| h.color == Some(c)))
            .filter(|h| {
                if cur_search.is_empty() {
                    return true;
                }
                h.content.to_ascii_lowercase().contains(&cur_search)
                    || h.comment
                        .as_deref()
                        .is_some_and(|c| c.to_ascii_lowercase().contains(&cur_search))
                    || h.context
                        .as_deref()
                        .is_some_and(|c| c.to_ascii_lowercase().contains(&cur_search))
                    || h.hashtags.iter().any(|t| t.contains(&cur_search))
                    || h.source
                        .as_url()
                        .is_some_and(|u| u.to_ascii_lowercase().contains(&cur_search))
            })
            .cloned()
            .collect();
        Rc::new(filtered)
    };

    let has_active_client_filters = apply_wot_filter
        || cur_bucket != HighlightSourceBucket::All
        || cur_commentary
        || cur_color.is_some()
        || !cur_search.is_empty();

    if !*feed.ready.read() {
        return rsx! {
            ClientInitializing {}
        };
    }

    let source_groups: Vec<SourceDigestGroup> = if *view_mode.read() == HighlightsViewMode::BySource
    {
        group_highlights_by_source(&visible_highlights)
    } else {
        Vec::new()
    };

    let has_route_filter = source.is_some() || tag.is_some();
    let tag_for_clear_src = tag.clone();
    let src_for_clear_tag = source.clone();

    rsx! {
        div { class: "flex flex-col min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            // Unified 52px frosted sticky header (Design System §8A)
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                // Row 1: mobile avatar trigger, title, scope switcher, WoT, view toggle, search, refresh
                div { class: "max-w-4xl mx-auto px-3 sm:px-4 h-[52px] flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        div { class: "flex items-center gap-2 min-w-0",
                            HighlighterIcon { class: "w-5 h-5 text-amber-500 shrink-0 hidden sm:block".to_string() }
                            h1 { class: "nb-font-editorial text-lg sm:text-xl font-bold tracking-tight text-foreground truncate",
                                "Highlights"
                            }
                        }
                    }

                    // Center / Right controls
                    div { class: "flex items-center gap-1.5 shrink-0",
                        // Scope segmented control
                        div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60 text-xs",
                            for scope_opt in [HighlightsScope::Following, HighlightsScope::Global] {
                                {
                                    let is_active = active_scope == scope_opt && !has_route_filter;
                                    rsx! {
                                        button {
                                            key: "{scope_opt.label()}",
                                            r#type: "button",
                                            class: if is_active {
                                                "px-2.5 py-1 rounded-full bg-background text-foreground font-semibold shadow-2xs transition cursor-pointer"
                                            } else {
                                                "px-2.5 py-1 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                if has_route_filter {
                                                    nav.push(Route::Highlights { source: None, tag: None });
                                                }
                                                requested_scope.set(scope_opt);
                                                effective_scope.set(scope_opt);
                                            },
                                            "{scope_opt.label()}"
                                        }
                                    }
                                }
                            }
                            if has_signer {
                                {
                                    let is_mine = active_scope == HighlightsScope::Mine && !has_route_filter;
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: if is_mine {
                                                "px-2.5 py-1 rounded-full bg-background text-foreground font-semibold shadow-2xs transition cursor-pointer"
                                            } else {
                                                "px-2.5 py-1 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                if has_route_filter {
                                                    nav.push(Route::Highlights { source: None, tag: None });
                                                }
                                                requested_scope.set(HighlightsScope::Mine);
                                                effective_scope.set(HighlightsScope::Mine);
                                            },
                                            "Mine"
                                        }
                                    }
                                }
                            }
                        }

                        if is_open_scope {
                            WotTogglePill {
                                active: *wot_only.read(),
                                compact: true,
                                on_toggle: move |_| {
                                    let next = !*wot_only.peek();
                                    wot_only.set(next);
                                },
                            }
                        }

                        // Stream / By Source segmented toggle
                        div {
                            class: "hidden sm:inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60",
                            title: "Switch view mode",
                            button {
                                r#type: "button",
                                aria_label: "Stream view",
                                title: "Chronological stream",
                                class: if *view_mode.read() == HighlightsViewMode::Stream {
                                    "p-1.5 rounded-full bg-background text-foreground shadow-2xs transition cursor-pointer"
                                } else {
                                    "p-1.5 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| view_mode.set(HighlightsViewMode::Stream),
                                ListIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                            button {
                                r#type: "button",
                                aria_label: "Group by source",
                                title: "Group by source",
                                class: if *view_mode.read() == HighlightsViewMode::BySource {
                                    "p-1.5 rounded-full bg-background text-foreground shadow-2xs transition cursor-pointer"
                                } else {
                                    "p-1.5 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| view_mode.set(HighlightsViewMode::BySource),
                                LayersIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }

                        button {
                            r#type: "button",
                            aria_label: "Search highlights",
                            title: "Filter highlights",
                            class: if *show_search.read() {
                                "p-1.5 rounded-full bg-blue-500/12 text-blue-500 transition cursor-pointer"
                            } else {
                                "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                            },
                            onclick: move |_| show_search.toggle(),
                            SearchIcon { class: "w-4 h-4".to_string() }
                        }

                        button {
                            r#type: "button",
                            aria_label: "Refresh highlights",
                            title: "Refresh",
                            class: "hidden sm:inline-flex p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| {
                                refresh_nonce.bump();
                            },
                            RefreshIcon { class: "w-4 h-4".to_string() }
                        }

                        div { class: "lg:hidden shrink-0",
                            PublishQueueIndicator {}
                        }
                    }
                }

                // Optional collapsible inline search bar
                if *show_search.read() {
                    div { class: "max-w-4xl mx-auto px-3 sm:px-4 pb-2.5",
                        div { class: "relative",
                            SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2".to_string() }
                            input {
                                r#type: "text",
                                class: "w-full pl-9 pr-9 py-1.5 text-sm rounded-full bg-muted/60 border border-border/70 focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                placeholder: "Filter by passage, reflection, source, or #tag…",
                                value: "{search_query}",
                                oninput: move |evt| search_query.set(evt.value()),
                            }
                            if !search_query.read().is_empty() {
                                button {
                                    r#type: "button",
                                    aria_label: "Clear search",
                                    class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-1 rounded-full text-muted-foreground hover:text-foreground cursor-pointer",
                                    onclick: move |_| search_query.set(String::new()),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }
                }

                // Row 2: Source-type filter pills + With Notes + Color swatches + Mobile view toggle
                div { class: "border-t border-border/50",
                    div { class: "max-w-4xl mx-auto px-3 sm:px-4 h-10 flex items-center gap-1.5 overflow-x-auto scrollbar-hide",
                        for bucket in HighlightSourceBucket::ALL {
                            {
                                let active = cur_bucket == *bucket;
                                let b = *bucket;
                                rsx! {
                                    button {
                                        key: "{b.label()}",
                                        r#type: "button",
                                        class: if active {
                                            "px-2.5 py-1 rounded-full text-xs font-semibold bg-blue-500/12 text-blue-500 shrink-0 transition cursor-pointer"
                                        } else {
                                            "px-2.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent/70 shrink-0 transition cursor-pointer"
                                        },
                                        onclick: move |_| source_bucket.set(b),
                                        "{b.label()}"
                                    }
                                }
                            }
                        }

                        span { class: "w-px h-4 bg-border/80 mx-1 shrink-0" }

                        button {
                            r#type: "button",
                            aria_pressed: cur_commentary,
                            class: if cur_commentary {
                                "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-semibold bg-amber-500/15 text-amber-700 dark:text-amber-300 shrink-0 transition cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent/70 shrink-0 transition cursor-pointer"
                            },
                            onclick: move |_| commentary_only.toggle(),
                            MessageCircleIcon { class: "w-3 h-3".to_string(), filled: false }
                            span { "With Notes" }
                        }

                        // Compact ribbon color swatches
                        div { class: "inline-flex items-center gap-1 ml-1 shrink-0",
                            for color in HighlightColor::ALL.iter().take(6) {
                                {
                                    let c = *color;
                                    let is_selected = cur_color == Some(c);
                                    rsx! {
                                        button {
                                            key: "{c.id()}",
                                            r#type: "button",
                                            title: "Filter by {c.label()} highlights",
                                            aria_label: "Filter by {c.label()}",
                                            aria_pressed: is_selected,
                                            class: if is_selected {
                                                "w-4 h-4 rounded-full {c.swatch_class()} ring-2 ring-offset-2 ring-offset-background ring-blue-500 transition cursor-pointer"
                                            } else {
                                                "w-3.5 h-3.5 rounded-full {c.swatch_class()} opacity-65 hover:opacity-100 transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                if *selected_color.peek() == Some(c) {
                                                    selected_color.set(None);
                                                } else {
                                                    selected_color.set(Some(c));
                                                }
                                            },
                                        }
                                    }
                                }
                            }
                        }

                        // Mobile Stream/By-Source toggle
                        button {
                            r#type: "button",
                            class: "sm:hidden ml-auto inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/70 text-foreground shrink-0 cursor-pointer",
                            onclick: move |_| {
                                let next = match *view_mode.peek() {
                                    HighlightsViewMode::Stream => HighlightsViewMode::BySource,
                                    HighlightsViewMode::BySource => HighlightsViewMode::Stream,
                                };
                                view_mode.set(next);
                            },
                            if *view_mode.read() == HighlightsViewMode::Stream {
                                LayersIcon { class: "w-3 h-3".to_string() }
                                span { "By Source" }
                            } else {
                                ListIcon { class: "w-3 h-3".to_string() }
                                span { "Stream" }
                            }
                        }
                    }
                }
            }

            // Main content area
            div {
                id: "{container_id}",
                class: "flex-1 w-full max-w-3xl mx-auto px-3 sm:px-4 py-4 space-y-4",

                // Active deep-link filter chips (source URL or #tag)
                if has_route_filter {
                    div { class: "flex flex-wrap items-center gap-2",
                        if let Some(ref src_url) = source {
                            div { class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-blue-500/12 text-blue-600 dark:text-blue-400 text-xs font-medium max-w-full",
                                GlobeIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                span { class: "truncate",
                                    "Source: {site_from_url(src_url).unwrap_or_else(|| src_url.clone())}"
                                }
                                button {
                                    r#type: "button",
                                    aria_label: "Clear source filter",
                                    class: "p-0.5 rounded-full hover:bg-blue-500/20 cursor-pointer",
                                    onclick: move |_| {
                                        nav.push(Route::Highlights {
                                            source: None,
                                            tag: tag_for_clear_src.clone(),
                                        });
                                    },
                                    XIcon { class: "w-3 h-3".to_string() }
                                }
                            }
                        }
                        if let Some(ref tag_str) = tag {
                            div { class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-blue-500/12 text-blue-600 dark:text-blue-400 text-xs font-medium",
                                span { "#{tag_str}" }
                                button {
                                    r#type: "button",
                                    aria_label: "Clear hashtag filter",
                                    class: "p-0.5 rounded-full hover:bg-blue-500/20 cursor-pointer",
                                    onclick: move |_| {
                                        nav.push(Route::Highlights {
                                            source: src_for_clear_tag.clone(),
                                            tag: None,
                                        });
                                    },
                                    XIcon { class: "w-3 h-3".to_string() }
                                }
                            }
                        }
                    }
                }

                NewItemsNotice {
                    count: *new_items.count.read(),
                    singular: "highlight",
                    plural: "highlights",
                    sticky_top_class: Some("top-[96px]"),
                    on_show: move |_| new_items.show.call(()),
                }

                if let Some(err) = feed.error.read().as_ref() {
                    div { class: "flex flex-col items-center justify-center py-16 text-center space-y-3",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-destructive",
                            HighlighterIcon { class: "w-6 h-6".to_string() }
                        }
                        h2 { class: "text-base font-semibold text-foreground", "Couldn't load highlights" }
                        p { class: "text-sm text-muted-foreground max-w-sm", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-full bg-blue-500 hover:bg-blue-600 text-white text-sm font-medium transition cursor-pointer",
                            onclick: move |_| {
                                refresh_nonce.bump();
                            },
                            "Try Again"
                        }
                    }
                } else if (*feed.loading.read() || !*feed.settled.read()) && feed.items.read().is_empty() {
                    div { class: "space-y-4",
                        for i in 0..5 {
                            HighlightCardSkeleton { key: "hl-skel-{i}" }
                        }
                    }
                } else if visible_highlights.is_empty() {
                    div { class: "flex flex-col items-center justify-center py-16 text-center space-y-3",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-amber-500",
                            HighlighterIcon { class: "w-6 h-6".to_string() }
                        }
                        h2 { class: "text-base font-semibold text-foreground",
                            if has_active_client_filters {
                                "No highlights match your current filters"
                            } else if active_scope == HighlightsScope::Mine {
                                "You haven't shared any highlights yet"
                            } else if active_scope == HighlightsScope::Following {
                                "No highlights from people you follow yet"
                            } else {
                                "No highlights found"
                            }
                        }
                        p { class: "text-sm text-muted-foreground max-w-md",
                            if apply_wot_filter {
                                "Try expanding outside your Web of Trust or clearing filters to explore more passages."
                            } else if active_scope == HighlightsScope::Mine {
                                "Highlight passages inside Articles, Wiki, Publications, Faith, or create a quote directly."
                            } else {
                                "Save memorable quotes from articles, books, notes, and web pages on Nostr."
                            }
                        }
                        div { class: "flex flex-wrap items-center justify-center gap-2 pt-1",
                            if has_active_client_filters {
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 rounded-full bg-muted hover:bg-accent text-foreground text-sm font-medium transition cursor-pointer",
                                    onclick: move |_| {
                                        wot_only.set(false);
                                        source_bucket.set(HighlightSourceBucket::All);
                                        commentary_only.set(false);
                                        selected_color.set(None);
                                        search_query.set(String::new());
                                    },
                                    "Show all highlights"
                                }
                            } else if has_signer {
                                Link {
                                    to: Route::HighlightNew {
                                        url: None,
                                        quote: None,
                                        source_addr: None,
                                        source_event: None,
                                    },
                                    class: "px-4 py-2 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-sm font-semibold shadow-sm hover:opacity-95 transition",
                                    "Create your first highlight"
                                }
                            }
                        }
                    }
                } else {
                    if *view_mode.read() == HighlightsViewMode::BySource {
                        div { class: "space-y-4",
                            for group in source_groups.into_iter() {
                                SourceDigestCard {
                                    key: "{group.key}",
                                    group,
                                    show_wot_cue: is_open_scope,
                                    on_deleted: move |eid: String| {
                                        deleted_ids.write().insert(eid);
                                    },
                                }
                            }
                        }
                    } else {
                        div { class: "space-y-4",
                            for highlight in visible_highlights.iter() {
                                div { key: "{highlight.event.id}", class: "nb-virtual-item",
                                    HighlightCard {
                                        event: highlight.event.clone(),
                                        show_wot_cue: is_open_scope,
                                        on_deleted: move |eid: String| {
                                            deleted_ids.write().insert(eid);
                                        },
                                    }
                                }
                            }
                        }
                    }

                    if feed.load_more_error.read().is_some() {
                        LoadMoreNotice {
                            on_retry: move |_| feed.retry_load_more.call(()),
                        }
                    }
                    div { id: "{feed.sentinel_id}", class: "h-4" }
                    if (*feed.loading.read() || *feed.loading_more.read()) && !feed.items.read().is_empty() {
                        div { class: "py-2", HighlightCardSkeleton {} }
                    }
                    if !*feed.has_more.read() && !feed.items.read().is_empty() {
                        div { class: "text-center py-6 text-muted-foreground text-xs",
                            "You've reached the end"
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, PartialEq)]
struct SourceDigestGroup {
    key: String,
    title: String,
    subtitle: Option<String>,
    kind_badge: String,
    external_url: Option<String>,
    highlights: Vec<Highlight>,
}

fn group_highlights_by_source(items: &[Highlight]) -> Vec<SourceDigestGroup> {
    let mut order: Vec<String> = Vec::new();
    let mut buckets: HashMap<String, Vec<Highlight>> = HashMap::new();

    for hl in items {
        let key = nip84::canonical_source_key(hl)
            .unwrap_or_else(|| format!("standalone:{}", hl.event.id.to_hex()));
        if !buckets.contains_key(&key) {
            order.push(key.clone());
        }
        buckets.entry(key).or_default().push(hl.clone());
    }

    let mut groups: Vec<SourceDigestGroup> = order
        .into_iter()
        .filter_map(|key| {
            let highlights = buckets.remove(&key)?;
            let sample = highlights.first()?;
            let (title, subtitle, kind_badge, external_url) = describe_source_group(sample);
            Some(SourceDigestGroup {
                key,
                title,
                subtitle,
                kind_badge,
                external_url,
                highlights,
            })
        })
        .collect();

    // Surface multi-highlight sources first, preserving recency within ties.
    groups.sort_compact_by(|a, b| {
        b.highlights
            .len()
            .cmp(&a.highlights.len())
            .then_with(|| {
                let ta = a.highlights.first().map(|h| h.created_at).unwrap_or(0);
                let tb = b.highlights.first().map(|h| h.created_at).unwrap_or(0);
                tb.cmp(&ta)
            })
    });
    groups
}

fn describe_source_group(sample: &Highlight) -> (String, Option<String>, String, Option<String>) {
    if let Some(ref sref) = sample.scripture_ref {
        return match sref {
            nip84::ScriptureHighlightRef::Bible {
                book,
                chapter,
                translation,
                ..
            } => (
                format!("{book} {chapter}"),
                translation.clone(),
                "Bible".to_string(),
                None,
            ),
            nip84::ScriptureHighlightRef::Quran { surah, edition, .. } => (
                format!("Surah {surah}"),
                edition.clone(),
                "Quran".to_string(),
                None,
            ),
        };
    }

    match &sample.source {
        HighlightSource::Article { coordinate, .. } => {
            let parts: Vec<&str> = coordinate.splitn(3, ':').collect();
            let kind = parts.first().and_then(|s| s.parse::<u16>().ok());
            let d_tag = parts.get(2).copied().unwrap_or("");
            let label = kind.map(singular_kind_label).unwrap_or("Article");
            let title = title_from_slug(d_tag).unwrap_or_else(|| label.to_string());
            (title, None, label.to_string(), None)
        }
        HighlightSource::Url(url) => {
            let site = site_from_url(url);
            let title = title_from_url(url)
                .or_else(|| site.clone())
                .unwrap_or_else(|| clean_tracking_params(url));
            let sub = site.filter(|s| s != &title);
            (
                title,
                sub,
                "Web".to_string(),
                is_valid_http_url(url).then(|| clean_tracking_params(url)),
            )
        }
        HighlightSource::Event { event_id, .. } => (
            format!("Note {}", truncate_pubkey(event_id)),
            None,
            "Note".to_string(),
            None,
        ),
        HighlightSource::Unknown => {
            if let Some(work) = sample
                .external_ids
                .iter()
                .find_map(|i| Nip73ExternalWork::parse(i))
            {
                (
                    work.display_title(),
                    None,
                    work.kind_label().to_string(),
                    work.external_href(),
                )
            } else {
                (
                    sample
                        .context
                        .clone()
                        .unwrap_or_else(|| "Standalone quote".to_string()),
                    None,
                    "Quote".to_string(),
                    None,
                )
            }
        }
    }
}

#[component]
fn SourceDigestCard(
    group: SourceDigestGroup,
    show_wot_cue: bool,
    on_deleted: EventHandler<String>,
) -> Element {
    let mut expanded = use_signal(|| group.highlights.len() <= 2);
    let count = group.highlights.len();

    // Unique highlighter pubkeys for overlapping avatar stack
    let mut unique_authors: Vec<String> = Vec::new();
    for h in &group.highlights {
        if !unique_authors.contains(&h.pubkey) {
            unique_authors.push(h.pubkey.clone());
        }
    }
    let visible_avatars: Vec<String> = unique_authors.iter().take(4).cloned().collect();
    let preview_items: Vec<Highlight> = if *expanded.read() {
        group.highlights.clone()
    } else {
        group.highlights.iter().take(2).cloned().collect()
    };

    rsx! {
        section { class: "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden",
            // Digest header
            div { class: "px-4 py-3 bg-muted/30 border-b border-border/60 flex items-center justify-between gap-3",
                div { class: "flex items-center gap-2.5 min-w-0",
                    div { class: "w-9 h-9 rounded-xl bg-amber-500/12 text-amber-600 dark:text-amber-400 flex items-center justify-center shrink-0",
                        match group.kind_badge.as_str() {
                            "Web" => rsx! { GlobeIcon { class: "w-4 h-4".to_string() } },
                            "Wiki" | "Publication" | "Chapter" => rsx! { BookClosedIcon { class: "w-4 h-4".to_string() } },
                            "Book" | "Bible" | "Quran" => rsx! { BookIcon { class: "w-4 h-4".to_string() } },
                            _ => rsx! { FileTextIcon { class: "w-4 h-4".to_string() } },
                        }
                    }
                    div { class: "min-w-0",
                        div { class: "flex items-center gap-2",
                            h2 { class: "text-sm font-semibold text-foreground truncate", "{group.title}" }
                            span { class: "px-2 py-0.5 rounded-full bg-secondary text-muted-foreground text-[10px] font-semibold uppercase tracking-wide shrink-0",
                                "{group.kind_badge}"
                            }
                        }
                        div { class: "flex items-center gap-2 text-xs text-muted-foreground mt-0.5",
                            if let Some(ref sub) = group.subtitle {
                                span { class: "truncate", "{sub}" }
                                span { "·" }
                            }
                            span {
                                {if count == 1 { "1 highlight".to_string() } else { format!("{count} highlights") }}
                            }
                        }
                    }
                }

                div { class: "flex items-center gap-2 shrink-0",
                    // Overlapping highlighter avatars
                    div { class: "flex -space-x-2",
                        for pk in visible_avatars.iter() {
                            {
                                let meta = profiles::get_profile_tracked(pk);
                                let name = meta
                                    .as_ref()
                                    .and_then(profiles::display_name_or_name)
                                    .unwrap_or_else(|| truncate_pubkey(pk));
                                let pic = meta
                                    .as_ref()
                                    .and_then(|m| m.picture.clone())
                                    .filter(|u| is_valid_http_url(u));
                                rsx! {
                                    UserAvatar {
                                        key: "av-{pk}",
                                        picture: pic,
                                        name: name.clone(),
                                        class: "w-6 h-6 rounded-full ring-2 ring-card overflow-hidden".to_string(),
                                        disc_class: "bg-primary/15 text-primary text-[10px] font-semibold".to_string(),
                                        alt: name,
                                    }
                                }
                            }
                        }
                    }
                    if let Some(ref href) = group.external_url {
                        a {
                            href: "{href}",
                            target: "_blank",
                            rel: "noopener noreferrer",
                            title: "Open source",
                            class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition",
                            ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
            }

            // Passages inside this source
            div { class: "divide-y divide-border/50",
                for hl in preview_items.iter() {
                    {
                        let ribbon = hl.color.unwrap_or(HighlightColor::Gold);
                        let eid = hl.event.id.to_hex();
                        let route = Route::AddressViewer {
                            address: note_route_id_with_kind(&eid, Some(&hl.pubkey), Some(hl.event.kind)),
                        };
                        let _ = (show_wot_cue, on_deleted);
                        rsx! {
                            Link {
                                key: "digest-{hl.event.id}",
                                to: route,
                                class: "block px-4 py-3 hover:bg-accent/35 transition",
                                div { class: "border-l-3 {ribbon.border_class()} pl-3",
                                    p { class: "nb-font-editorial text-sm text-foreground leading-relaxed line-clamp-4",
                                        "“{hl.content}”"
                                    }
                                    if let Some(ref cmt) = hl.comment {
                                        if !cmt.trim().is_empty() {
                                            p { class: "text-xs text-muted-foreground mt-1.5 line-clamp-2",
                                                "{cmt}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if count > 2 {
                button {
                    r#type: "button",
                    class: "w-full py-2 px-4 text-xs font-medium text-blue-500 hover:bg-blue-500/5 border-t border-border/50 flex items-center justify-center gap-1 transition cursor-pointer",
                    onclick: move |_| expanded.toggle(),
                    if *expanded.read() {
                        ChevronUpIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "Show fewer" }
                    } else {
                        ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "Show all {count} highlights" }
                    }
                }
            }
        }
    }
}

async fn fetch_highlights_by_hashtag(
    tag: &str,
    limit: usize,
    until: Option<u64>,
) -> Result<Vec<Highlight>, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    nostr_client::ensure_relays_ready(&client).await;
    let mut filter = Filter::new()
        .kind(nip84::highlight_kind())
        .hashtag(tag.trim().trim_start_matches('#').to_ascii_lowercase())
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(nostr_sdk::prelude::Timestamp::from_secs(ts));
    }
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch highlights for #{tag}: {e}"))?;
    let mut items: Vec<Highlight> = events
        .iter()
        .filter_map(nip84::parse_highlight_trusted)
        .collect();
    items.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(items)
}

/// Load highlights from people the user follows.
/// Returns `(highlights, did_fallback)`, where `did_fallback == true` means the
/// global feed stood in because the user is logged out or follows nobody.
async fn load_following_highlights(
    until: Option<u64>,
    followed_out: &mut Option<Vec<PublicKey>>,
) -> Result<(Vec<Highlight>, bool), String> {
    let pubkey_hex = match auth_store::get_pubkey() {
        Some(pk) => pk,
        None => {
            let highlights = nip84::fetch_global_highlights(PAGE_SIZE, until).await?;
            return Ok((highlights, true));
        }
    };
    let contacts = match nostr_client::fetch_contacts(pubkey_hex).await {
        Ok(contacts) => contacts,
        Err(e) => {
            log::warn!("Failed to fetch contacts, falling back to global highlights: {e}");
            let highlights = nip84::fetch_global_highlights(PAGE_SIZE, until).await?;
            return Ok((highlights, true));
        }
    };
    if contacts.is_empty() {
        let highlights = nip84::fetch_global_highlights(PAGE_SIZE, until).await?;
        return Ok((highlights, true));
    }
    let authors: Vec<PublicKey> = contacts
        .iter()
        .filter_map(|c| PublicKey::parse(c).ok())
        .collect();
    if authors.is_empty() {
        let highlights = nip84::fetch_global_highlights(PAGE_SIZE, until).await?;
        return Ok((highlights, true));
    }
    *followed_out = Some(authors.clone());
    let highlights = nip84::fetch_highlights_by_authors(authors, PAGE_SIZE, until).await?;
    Ok((highlights, false))
}
