use crate::components::icons::{AlertTriangleIcon, BarChartIcon, RefreshIcon, ShieldIcon};
use crate::components::{NoteCard, NoteCardSkeleton, PublishQueueIndicator, WotTogglePill};
use crate::hooks::use_viewport_engagement::{
    spawn_coalesced_count_flush, use_viewport_engagement_observer,
};
use crate::hooks::{
    use_mute_block_cache, use_nostr_resource_public_for, use_stale_guard, use_windowed_list_scoped,
    NostrResourceState, WindowConfig,
};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::services::search::sidebar_discovery::{self, HotPostItem, HotPostSource, NostrarchivesNote};
use crate::services::trending::TrendingNote;
use crate::stores::nostr_client;
use crate::stores::social::wot_store;
use dioxus::prelude::*;
use nostr::event::Signature;
use nostr_sdk::prelude::{Event as NostrEvent, EventId, Kind, PublicKey, Tag, Timestamp};

const SOURCES: [HotPostSource; 3] = [
    HotPostSource::NostrWine,
    HotPostSource::Ditto,
    HotPostSource::Nostrarchives,
];

#[component]
pub fn Trending(source: Option<String>) -> Element {
    let initial_source = source
        .as_deref()
        .and_then(HotPostSource::from_query)
        .unwrap_or(HotPostSource::NostrWine);
    let mut active_source = use_signal(|| initial_source);
    let mut wot_only = use_signal(|| false);
    let nav = navigator();
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();

    use_effect(use_reactive(&source, move |param| {
        let next = param
            .as_deref()
            .and_then(HotPostSource::from_query)
            .unwrap_or(HotPostSource::NostrWine);
        if *active_source.peek() != next {
            active_source.set(next);
        }
    }));

    let current_source = *active_source.read();
    let mut events_resource =
        use_nostr_resource_public_for(&current_source, |src| async move {
            load_trending_events(src).await
        });
    let events_state = events_resource.state();

    let trending_list_id = use_hook(|| format!("nb-trending-list-{}", uuid::Uuid::new_v4()));
    let pending_count_flush = use_signal(Vec::<EventId>::new);
    let count_flush_nonce = use_stale_guard();
    let engagement_observer = use_viewport_engagement_observer(
        Some(trending_list_id.clone()),
        pending_count_flush,
        count_flush_nonce,
    );
    use_effect(move || {
        let nonce = count_flush_nonce.track();
        spawn_coalesced_count_flush(nonce, count_flush_nonce, pending_count_flush, 20);
    });
    use_effect(use_reactive(&current_source, move |_| {
        engagement_observer.reset();
    }));

    let _wot_rev = *wot_store::WOT_VERSION.read();
    let apply_wot = *wot_only.read() && wot_store::is_wot_active();
    let (raw_count, visible_all): (usize, Vec<NostrEvent>) = match &*events_state.read() {
        NostrResourceState::Loaded(data) => {
            let total = data.len();
            let filtered = if apply_wot {
                data.iter()
                    .filter(|ev| wot_store::is_known_or_trusted(&ev.pubkey.to_hex()))
                    .cloned()
                    .collect()
            } else {
                data.clone()
            };
            (total, filtered)
        }
        _ => (0, Vec::new()),
    };

    let head_key = visible_all.first().map(|e| e.id.to_hex());
    let list_window = use_windowed_list_scoped(
        visible_all.len(),
        head_key,
        Some(trending_list_id.clone()),
        WindowConfig::FEED,
    );
    let windowed_events = &visible_all[list_window.range()];
    let is_loading = events_resource.is_loading();

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            header { class: "sticky top-0 z-20 border-b border-border/70 bg-background/85 backdrop-blur-md pt-safe-top lg:pt-0",
                div { class: "h-[52px] flex items-center justify-between gap-2 px-3 sm:px-4",
                    div { class: "flex items-center gap-2 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        div { class: "w-7 h-7 rounded-full bg-blue-500/12 text-blue-500 flex items-center justify-center shrink-0",
                            BarChartIcon { class: "w-4 h-4".to_string() }
                        }
                        h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                            "Trending"
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        WotTogglePill {
                            active: *wot_only.read(),
                            compact: true,
                            on_toggle: move |_| {
                                let cur = *wot_only.peek();
                                wot_only.set(!cur);
                            },
                        }
                        button {
                            r#type: "button",
                            aria_label: "Refresh trending posts",
                            title: "Refresh feed",
                            class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                            disabled: is_loading,
                            onclick: move |_| {
                                events_resource.restart();
                            },
                            RefreshIcon {
                                class: if is_loading {
                                    "w-4 h-4 animate-spin".to_string()
                                } else {
                                    "w-4 h-4".to_string()
                                },
                            }
                        }
                        div { class: "lg:hidden shrink-0",
                            PublishQueueIndicator {}
                        }
                    }
                }
                div { class: "h-10 px-3 sm:px-4 border-t border-border/50 flex items-center gap-1.5 overflow-x-auto scrollbar-hide",
                    for src in SOURCES {
                        {
                            let is_active = current_source == src;
                            rsx! {
                                button {
                                    key: "{src.query_value()}",
                                    r#type: "button",
                                    aria_pressed: "{is_active}",
                                    class: if is_active {
                                        "px-3 py-1 rounded-full text-xs font-semibold bg-blue-500/12 text-blue-600 dark:text-blue-400 whitespace-nowrap transition cursor-pointer"
                                    } else {
                                        "px-3 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent whitespace-nowrap transition cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        if *active_source.peek() != src {
                                            active_source.set(src);
                                            nav.replace(Route::Trending {
                                                source: Some(src.query_value().to_string()),
                                            });
                                        }
                                    },
                                    "{src.label()}"
                                }
                            }
                        }
                    }
                }
            }

            match &*events_state.read() {
                NostrResourceState::Error(e) => rsx! {
                    div { class: "p-4",
                        div { class: "rounded-2xl bg-destructive/10 border border-destructive/30 p-4 text-sm text-destructive flex items-start gap-2.5",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                            span { "{e}" }
                        }
                    }
                },
                NostrResourceState::Loading | NostrResourceState::Initializing => rsx! {
                    div { class: "divide-y divide-border",
                        for idx in 0..5 {
                            NoteCardSkeleton { key: "trend-sk-{idx}" }
                        }
                    }
                },
                NostrResourceState::Loaded(_) if !visible_all.is_empty() => rsx! {
                    div { id: "{trending_list_id}", class: "divide-y divide-border",
                        if list_window.top_spacer_px > 0.0 {
                            div {
                                aria_hidden: "true",
                                style: "height: {list_window.top_spacer_px:.0}px;",
                            }
                        }
                        for (offset, event) in windowed_events.iter().enumerate() {
                            div {
                                key: "{event.id}",
                                class: "nb-virtual-item",
                                "data-virtual-index": "{list_window.start + offset}",
                                NoteCard {
                                    event: event.clone(),
                                    collapsible: true,
                                    managed_counts: true,
                                    show_wot_cue: true,
                                    cached_muted_posts: cached_muted_posts.read().clone(),
                                    cached_blocked_users: cached_blocked_users.read().clone(),
                                    cached_muted_words: cached_muted_words.read().clone(),
                                }
                            }
                        }
                        if list_window.bottom_spacer_px > 0.0 {
                            div {
                                aria_hidden: "true",
                                style: "height: {list_window.bottom_spacer_px:.0}px;",
                            }
                        }
                    }
                },
                NostrResourceState::Loaded(_) if apply_wot && raw_count > 0 => rsx! {
                    div { class: "flex flex-col items-center justify-center py-16 px-6 text-center",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface text-emerald-500 flex items-center justify-center mb-4",
                            ShieldIcon { class: "w-6 h-6".to_string() }
                        }
                        h3 { class: "mb-1 text-base font-semibold text-foreground",
                            "No trending posts in your Web of Trust"
                        }
                        p { class: "mb-4 text-sm text-muted-foreground max-w-sm",
                            "{raw_count} trending posts are available from {current_source.label()} outside your trust graph."
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-full bg-blue-500 hover:bg-blue-600 text-white text-sm font-semibold shadow-sm shadow-blue-500/25 transition cursor-pointer",
                            onclick: move |_| wot_only.set(false),
                            "Show all posts"
                        }
                    }
                },
                NostrResourceState::Loaded(_) => rsx! {
                    div { class: "flex flex-col items-center justify-center py-16 px-6 text-center",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center mb-4",
                            BarChartIcon { class: "w-6 h-6".to_string() }
                        }
                        h3 { class: "mb-1 text-base font-semibold text-foreground", "No trending posts" }
                        p { class: "text-sm text-muted-foreground",
                            "Check back later or try another trending source above."
                        }
                    }
                },
                NostrResourceState::AuthRequired => rsx! {},
            }
        }
    }
}

async fn load_trending_events(source: HotPostSource) -> Result<Vec<NostrEvent>, String> {
    let items = sidebar_discovery::get_hot_posts(source, 100).await?;
    let filtered = filter_hot_posts(items).await;
    filtered
        .into_iter()
        .map(|item| match item {
            HotPostItem::NostrWine(note) => convert_trending_to_event(&note),
            HotPostItem::Ditto(event) => Ok(event),
            HotPostItem::Nostrarchives(note) => convert_nostrarchives_to_event(&note),
        })
        .collect()
}

async fn filter_hot_posts(items: Vec<HotPostItem>) -> Vec<HotPostItem> {
    let mute_data = nostr_client::get_mute_list_data().await.unwrap_or_default();
    items
        .into_iter()
        .filter(|item| {
            let (pubkey, event_id) = match item {
                HotPostItem::NostrWine(note) => (note.event.pubkey.clone(), note.event.id.clone()),
                HotPostItem::Ditto(event) => (event.pubkey.to_hex(), event.id.to_hex()),
                HotPostItem::Nostrarchives(note) => (note.pubkey.clone(), note.id.clone()),
            };
            if mute_data.blocked_users.contains(&pubkey)
                || mute_data.muted_posts.contains(&event_id)
            {
                return false;
            }
            if !mute_data.muted_words.is_empty() {
                let (content, hashtags) = match item {
                    HotPostItem::NostrWine(note) => (
                        note.event.content.clone(),
                        note.event
                            .tags
                            .iter()
                            .filter(|t| t.len() > 1 && t[0] == "t")
                            .filter_map(|t| t.get(1).cloned())
                            .collect::<Vec<String>>(),
                    ),
                    HotPostItem::Ditto(event) => (
                        event.content.clone(),
                        event
                            .tags
                            .iter()
                            .filter(|tag| tag.kind() == "t")
                            .filter_map(|tag| tag.content().map(|s| s.to_string()))
                            .collect::<Vec<String>>(),
                    ),
                    HotPostItem::Nostrarchives(note) => (
                        note.content.clone(),
                        note.tags
                            .iter()
                            .filter(|t| t.len() > 1 && t[0] == "t")
                            .filter_map(|t| t.get(1).cloned())
                            .collect::<Vec<String>>(),
                    ),
                };
                if crate::utils::content_filter::contains_muted_word(
                    &content,
                    &hashtags,
                    &mute_data.muted_words,
                ) {
                    return false;
                }
            }
            true
        })
        .collect()
}

fn convert_trending_to_event(note: &TrendingNote) -> Result<NostrEvent, String> {
    let event_id =
        EventId::from_hex(&note.event.id).map_err(|e| format!("Invalid event ID: {e}"))?;
    let pubkey =
        PublicKey::from_hex(&note.event.pubkey).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let created_at = Timestamp::from(note.event.created_at);
    let kind = Kind::from(note.event.kind);
    let tags: Vec<Tag> = note
        .event
        .tags
        .iter()
        .filter_map(|tag_vec| {
            if tag_vec.is_empty() {
                return None;
            }
            Tag::parse(tag_vec.iter().map(|s| s.as_str())).ok()
        })
        .collect();
    let sig_bytes =
        hex::decode(&note.event.sig).map_err(|e| format!("Invalid signature hex: {e}"))?;
    let sig = Signature::from_slice(&sig_bytes).map_err(|e| format!("Invalid signature: {e}"))?;
    Ok(NostrEvent::new(
        event_id,
        pubkey,
        created_at,
        kind,
        tags,
        note.event.content.clone(),
        sig,
    ))
}

fn convert_nostrarchives_to_event(note: &NostrarchivesNote) -> Result<NostrEvent, String> {
    let event_id = EventId::from_hex(&note.id).map_err(|e| format!("Invalid event ID: {e}"))?;
    let pubkey =
        PublicKey::from_hex(&note.pubkey).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let created_at = Timestamp::from(note.created_at as u64);
    let kind = Kind::from(note.kind as u16);
    let tags: Vec<Tag> = note
        .tags
        .iter()
        .filter_map(|tag_vec| {
            if tag_vec.is_empty() {
                return None;
            }
            Tag::parse(tag_vec.iter().map(|s| s.as_str())).ok()
        })
        .collect();
    let sig_bytes = hex::decode(&note.sig).map_err(|e| format!("Invalid signature hex: {e}"))?;
    let sig = Signature::from_slice(&sig_bytes).map_err(|e| format!("Invalid signature: {e}"))?;
    Ok(NostrEvent::new(
        event_id,
        pubkey,
        created_at,
        kind,
        tags,
        note.content.clone(),
        sig,
    ))
}
