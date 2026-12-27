//! Voice Messages Hub (`/voicemessages`, Audio Suite Lounge).
//!
//! NIP-A0 (`kind 1222` voice clips & `kind 1244` voice replies) with:
//! - `.nb-audio-header` unified `52px` frosted bar (zero redundant page-level `+`)
//! - `All · Clips · Replies` filter pills
//! - `WotTogglePill` + `WotAuthorCue` + `NoteFollowReportBanner` on `Global`
//! - Windowed virtualized list (`use_windowed_list_scoped`) & `VoiceMessageCardSkeleton`
use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{AlertTriangleIcon, MicrophoneIcon, RefreshIcon};
use crate::components::{
    ClientInitializing, FeedTypeDropdown, FeedTypeOption, LoadMoreNotice, NewItemsNotice,
    PublishQueueIndicator, VoiceMessageCard, VoiceMessageCardSkeleton, WotTogglePill,
};
use crate::hooks::{
    use_new_feed_items, use_paginated_feed, FeedPage, LiveSubscriptionFilter, Paint,
};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::social::wot_store;
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind, PublicKey, Timestamp};
use std::time::Duration;

const PAGE_SIZE: usize = 50;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum VoiceKindFilter {
    All,
    Clips,
    Replies,
}

#[component]
pub fn VoiceMessages() -> Element {
    let mut feed_type = use_signal(|| FeedType::Following);
    let mut kind_filter = use_signal(|| VoiceKindFilter::All);
    let mut wot_only = use_signal(|| false);
    let mut followed: Signal<Option<Vec<PublicKey>>> = use_signal(|| None);
    let current_type = *feed_type.read();

    let feed = use_paginated_feed(
        current_type,
        || true,
        move |current: FeedType, until: Option<u64>, paint: Paint<Event>| async move {
            let authors = match current {
                FeedType::Global => None::<Vec<PublicKey>>,
                FeedType::Following => Some(match followed_authors().await {
                    Ok(authors) => {
                        let a_clone = authors.clone();
                        paint.if_current(|| followed.set(Some(a_clone)));
                        authors
                    }
                    Err(e) => return Err(e),
                }),
            };
            Ok(FeedPage::sized(
                load_voice_messages(until, authors.as_deref()).await?,
                |event: &Event| event.created_at.as_secs().saturating_sub(1),
                PAGE_SIZE,
            ))
        },
        |event: &Event| event.id,
    );

    let live_filter = match current_type {
        FeedType::Following => match followed.read().as_ref() {
            Some(authors) if !authors.is_empty() => Some(LiveSubscriptionFilter::Following {
                base: Filter::new().kinds(vec![Kind::VoiceMessage, Kind::VoiceMessageReply]),
                authors: authors.clone(),
            }),
            _ => None,
        },
        FeedType::Global => Some(LiveSubscriptionFilter::Global(
            Filter::new().kinds(vec![Kind::VoiceMessage, Kind::VoiceMessageReply]),
        )),
    };

    let new_items = use_new_feed_items(
        &feed,
        live_filter,
        current_type,
        |event: &Event| event.id,
        move |event: &Event| {
            if event.kind != Kind::VoiceMessage && event.kind != Kind::VoiceMessageReply {
                return false;
            }
            if *feed_type.peek() == FeedType::Following {
                followed
                    .peek()
                    .as_ref()
                    .is_some_and(|authors| authors.contains(&event.pubkey))
            } else {
                true
            }
        },
    );

    let is_global = current_type == FeedType::Global;
    let cur_kind = *kind_filter.read();
    let apply_wot = is_global && *wot_only.read() && wot_store::is_wot_active();
    let raw_snapshot = feed.items.read().clone();
    let filtered_snapshot: Vec<Event> = raw_snapshot
        .iter()
        .filter(|ev| {
            match cur_kind {
                VoiceKindFilter::All => {}
                VoiceKindFilter::Clips if ev.kind != Kind::VoiceMessage => return false,
                VoiceKindFilter::Replies if ev.kind != Kind::VoiceMessageReply => return false,
                _ => {}
            }
            !apply_wot || wot_store::is_known_or_trusted(&ev.pubkey.to_hex())
        })
        .cloned()
        .collect();

    let voice_list_id = use_hook(|| format!("nb-voice-list-{}", uuid::Uuid::new_v4()));
    let head_key = filtered_snapshot.first().map(|e| e.id.to_hex());
    let window = crate::hooks::use_windowed_list_scoped(
        filtered_snapshot.len(),
        head_key,
        Some(voice_list_id.clone()),
        crate::hooks::WindowConfig::FEED,
    );
    let visible_items = &filtered_snapshot[window.range()];
    let is_refreshing = *feed.loading.read();

    rsx! {
        div { class: "min-h-screen",
            // Audio Suite unified 52px frosted sticky header
            div { class: "sticky top-0 z-20 nb-audio-header border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        MobileMenuAvatarTrigger {}
                        div { class: "hidden sm:flex w-7 h-7 rounded-full nb-orb-surface items-center justify-center text-amber-500 shrink-0",
                            MicrophoneIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                        h1 { class: "nb-font-editorial text-lg font-bold tracking-tight hidden sm:block",
                            "Voice"
                        }
                        FeedTypeDropdown {
                            selected: current_type,
                            options: vec![
                                FeedTypeOption::with_description(
                                    FeedType::Following,
                                    FeedType::Following.label(),
                                    "Voice clips from people you follow",
                                ),
                                FeedTypeOption::with_description(
                                    FeedType::Global,
                                    FeedType::Global.label(),
                                    "Public voice clips across Nostr",
                                ),
                            ],
                            on_select: move |next: FeedType| feed_type.set(next),
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        if is_global {
                            WotTogglePill {
                                active: *wot_only.read(),
                                compact: true,
                                on_toggle: move |_| {
                                    let next = !*wot_only.peek();
                                    wot_only.set(next);
                                },
                            }
                        }
                        button {
                            r#type: "button",
                            class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-50",
                            aria_label: "Refresh voice messages",
                            title: "Refresh",
                            disabled: is_refreshing,
                            onclick: move |_| feed.refresh.call(()),
                            RefreshIcon {
                                class: if is_refreshing {
                                    "w-4 h-4 animate-spin".to_string()
                                } else {
                                    "w-4 h-4".to_string()
                                },
                            }
                        }
                        div { class: "lg:hidden",
                            PublishQueueIndicator {}
                        }
                    }
                }

                // Clips / Replies filter rail
                div { class: "px-4 py-2 border-t border-border/50 flex items-center gap-1.5 overflow-x-auto scrollbar-hide",
                    for (kf, label) in [
                        (VoiceKindFilter::All, "All"),
                        (VoiceKindFilter::Clips, "Clips"),
                        (VoiceKindFilter::Replies, "Replies"),
                    ] {
                        {
                            let active = cur_kind == kf;
                            rsx! {
                                button {
                                    key: "vk-{label}",
                                    r#type: "button",
                                    class: if active {
                                        "px-3 py-1 rounded-full text-xs font-semibold bg-blue-500/12 text-blue-500 whitespace-nowrap transition cursor-pointer"
                                    } else {
                                        "px-3 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground whitespace-nowrap transition cursor-pointer"
                                    },
                                    onclick: move |_| kind_filter.set(kf),
                                    "{label}"
                                }
                            }
                        }
                    }
                }
            }

            div {
                NewItemsNotice {
                    count: *new_items.count.read(),
                    singular: "voice message",
                    plural: "voice messages",
                    sticky_top_class: None,
                    on_show: move |_| new_items.show.call(()),
                }
                if !*feed.ready.read() {
                    ClientInitializing {}
                } else if raw_snapshot.is_empty()
                    && (*feed.loading.read() || !*feed.settled.read())
                    && feed.error.read().is_none()
                {
                    div {
                        for i in 0..4 {
                            VoiceMessageCardSkeleton { key: "vm-skel-{i}" }
                        }
                    }
                } else if let Some(err) = feed.error.read().as_ref() {
                    div { class: "flex flex-col items-center justify-center py-16 px-6 text-center space-y-3",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-destructive",
                            AlertTriangleIcon { class: "w-7 h-7".to_string() }
                        }
                        h3 { class: "text-base font-semibold", "Could not load voice messages" }
                        p { class: "text-sm text-muted-foreground max-w-sm", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-5 py-2 rounded-full bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition cursor-pointer",
                            onclick: move |_| feed.refresh.call(()),
                            "Try Again"
                        }
                    }
                } else if filtered_snapshot.is_empty() && !*feed.loading.read() && *feed.settled.read() {
                    div { class: "flex flex-col items-center justify-center py-16 px-6 text-center space-y-3",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-amber-500",
                            MicrophoneIcon { class: "w-7 h-7".to_string() }
                        }
                        h3 { class: "text-base font-semibold",
                            if apply_wot {
                                "No voice messages from your Web of Trust on this page"
                            } else if !raw_snapshot.is_empty() {
                                "No matching voice clips on this page"
                            } else {
                                "No voice messages yet"
                            }
                        }
                        p { class: "text-sm text-muted-foreground max-w-sm",
                            if apply_wot {
                                "Show all voice messages or load older clips."
                            } else if current_type == FeedType::Following {
                                "Short audio clips from people you follow will appear here."
                            } else {
                                "Short NIP-A0 audio clips across Nostr will appear here."
                            }
                        }
                        div { class: "flex items-center gap-2 pt-1",
                            if apply_wot {
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 rounded-full bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition cursor-pointer",
                                    onclick: move |_| wot_only.set(false),
                                    "Show all voice messages"
                                }
                            } else if !raw_snapshot.is_empty() {
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 rounded-full bg-muted hover:bg-accent text-xs font-semibold transition cursor-pointer",
                                    onclick: move |_| kind_filter.set(VoiceKindFilter::All),
                                    "Show All"
                                }
                            } else {
                                Link {
                                    to: Route::VoiceMessageNew {},
                                    class: "px-5 py-2 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-xs font-semibold shadow-sm shadow-blue-500/25 hover:opacity-95 transition",
                                    "Record a Voice Message"
                                }
                            }
                        }
                    }
                } else {
                    div { id: "{voice_list_id}",
                        if window.top_spacer_px > 0.0 {
                            div {
                                aria_hidden: "true",
                                style: "height: {window.top_spacer_px:.0}px;",
                            }
                        }
                        for (offset, event) in visible_items.iter().enumerate() {
                            div {
                                key: "{event.id}",
                                class: "nb-virtual-item",
                                "data-virtual-index": "{window.start + offset}",
                                VoiceMessageCard {
                                    event: event.clone(),
                                    show_wot_cue: is_global,
                                    show_report_banner: is_global,
                                }
                            }
                        }
                        if window.bottom_spacer_px > 0.0 {
                            div {
                                aria_hidden: "true",
                                style: "height: {window.bottom_spacer_px:.0}px;",
                            }
                        }
                    }
                    if feed.load_more_error.read().is_some() {
                        LoadMoreNotice {
                            on_retry: move |_| feed.retry_load_more.call(()),
                        }
                    }
                    div { id: "{feed.sentinel_id}", class: "p-8 flex justify-center",
                        if *feed.loading.read() || *feed.loading_more.read() || !*feed.settled.read() {
                            div { class: "flex items-center gap-3 text-muted-foreground text-sm",
                                span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                "Loading more..."
                            }
                        } else if !*feed.has_more.read() {
                            p { class: "text-muted-foreground text-xs",
                                "No more voice messages to load"
                            }
                        }
                    }
                }
            }
        }
    }
}

async fn followed_authors() -> Result<Vec<PublicKey>, String> {
    let pubkey_str = auth_store::get_pubkey()
        .ok_or("Not authenticated. Please sign in to view your following feed.")?;
    let contacts = nostr_client::fetch_contacts(pubkey_str).await?;
    Ok(contacts
        .iter()
        .filter_map(|contact| PublicKey::parse(contact).ok())
        .collect())
}

async fn load_voice_messages(
    until: Option<u64>,
    authors: Option<&[PublicKey]>,
) -> Result<Vec<Event>, String> {
    let mut filter = Filter::new()
        .kinds(vec![Kind::VoiceMessage, Kind::VoiceMessageReply])
        .limit(PAGE_SIZE);
    if let Some(authors) = authors {
        if authors.is_empty() {
            return Ok(Vec::new());
        }
        filter = filter.authors(authors.to_vec());
    }
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    }
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to fetch voice messages: {}", e))?;
    let mut page: Vec<Event> = events.into_iter().collect();
    page.sort_compact_by_key(|event| std::cmp::Reverse(event.created_at));
    Ok(page)
}
