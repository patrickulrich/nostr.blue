use crate::components::{ClientInitializing, LoadMoreNotice, VoiceMessageCard};
use crate::hooks::{use_paginated_feed, FeedPage, Paint};
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind, PublicKey, Timestamp};
use std::time::Duration;

/// How many voice messages a page holds, in both feeds.
const PAGE_SIZE: usize = 50;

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

#[component]
pub fn VoiceMessages() -> Element {
    let mut feed_type = use_signal(|| FeedType::Following);
    let mut show_dropdown = use_signal(|| false);
    let current_type = *feed_type.read();
    let feed = use_paginated_feed(
        current_type,
        || true,
        move |current: FeedType, until: Option<u64>, _paint: Paint<Event>| async move {
            let authors = match current {
                FeedType::Global => None::<Vec<PublicKey>>,
                FeedType::Following => Some(match followed_authors().await {
                    Ok(authors) => authors,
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

    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-20 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "px-4 py-3 flex items-center justify-between",
                    div { class: "relative",
                        button {
                            class: "text-xl font-bold flex items-center gap-2 hover:bg-accent px-3 py-1 rounded-lg transition",
                            onclick: move |_| {
                                let current = *show_dropdown.read();
                                show_dropdown.set(!current);
                            },
                            "🎤 {feed_type.read().label()}"
                            span { class: "text-sm", "▼" }
                        }
                        if *show_dropdown.read() {
                            div { class: "absolute top-full left-0 mt-1 bg-card border border-border rounded-lg shadow-lg overflow-hidden z-30 min-w-[150px]",
                                button {
                                    class: "w-full px-4 py-2 text-left hover:bg-accent transition",
                                    onclick: move |_| {
                                        feed_type.set(FeedType::Following);
                                        show_dropdown.set(false);
                                    },
                                    "Following"
                                }
                                button {
                                    class: "w-full px-4 py-2 text-left hover:bg-accent transition",
                                    onclick: move |_| {
                                        feed_type.set(FeedType::Global);
                                        show_dropdown.set(false);
                                    },
                                    "Global"
                                }
                            }
                        }
                    }
                    button {
                        class: "px-4 py-2 text-sm rounded-lg hover:bg-accent transition",
                        onclick: move |_| feed.refresh.call(()),
                        "↻ Refresh"
                    }
                }
            }
            div { class: "max-w-2xl mx-auto",
                if !*feed.ready.read() {
                    ClientInitializing {}
                } else if let Some(err) = feed.error.read().as_ref() {
                    div { class: "text-center py-12 px-4",
                        div { class: "text-6xl mb-4", "⚠️" }
                        h3 { class: "text-xl font-semibold mb-2", "Error" }
                        p { class: "text-muted-foreground", "{err}" }
                        button {
                            class: "mt-4 px-6 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                            onclick: move |_| feed.refresh.call(()),
                            "Try Again"
                        }
                    }
                } else if feed.items.read().is_empty() && !*feed.loading.read() && *feed.settled.read() {
                    div { class: "text-center py-12 px-4",
                        div { class: "text-6xl mb-4", "🎤" }
                        h3 { class: "text-xl font-semibold mb-2", "No voice messages yet" }
                        p { class: "text-muted-foreground",
                            if *feed_type.read() == FeedType::Following {
                                "Voice messages from people you follow will appear here"
                            } else {
                                "Voice messages from everyone will appear here"
                            }
                        }
                    }
                } else {
                    div { class: "divide-y divide-border",
                        for event in feed.items.read().iter() {
                            VoiceMessageCard { key: "{event.id}", event: event.clone() }
                        }
                    }
                    if feed.load_more_error.read().is_some() {
                        LoadMoreNotice {
                            on_retry: move |_| feed.retry_load_more.call(()),
                        }
                    }
                    div { id: "{feed.sentinel_id}", class: "p-8 flex justify-center",
                        if *feed.loading.read() || *feed.loading_more.read() || !*feed.settled.read() {
                            div { class: "flex items-center gap-3 text-muted-foreground",
                                span { class: "inline-block w-5 h-5 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                "Loading more..."
                            }
                        } else if !*feed.has_more.read() {
                            p { class: "text-muted-foreground text-sm",
                                "No more voice messages to load"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Whom the signed-in reader follows; nobody, signed out or followed by
/// no one, reads as an empty list (a following feed with nothing in it).
async fn followed_authors() -> Result<Vec<PublicKey>, String> {
    let pubkey_str = auth_store::get_pubkey()
        .ok_or("Not authenticated. Please sign in to view your following feed.")?;
    let contacts = nostr_client::fetch_contacts(pubkey_str).await?;
    Ok(contacts
        .iter()
        .filter_map(|contact| PublicKey::parse(contact).ok())
        .collect())
}

/// One page of voice messages — everyone's, or `authors`' — the `PAGE_SIZE`
/// before `until`, newest first.
async fn load_voice_messages(until: Option<u64>, authors: Option<&[PublicKey]>) -> Result<Vec<Event>, String> {
    let mut filter = Filter::new()
        .kinds(vec![Kind::VoiceMessage, Kind::VoiceMessageReply])
        .limit(PAGE_SIZE);
    if let Some(authors) = authors {
        filter = filter.authors(authors.to_vec());
    }
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    }
    let events = nostr_client::fetch_events_from_connected_relays(
        filter,
        Duration::from_secs(10),
    )
    .await
    .map_err(|e| format!("Failed to fetch voice messages: {}", e))?;
    let mut page: Vec<Event> = events.into_iter().collect();
    page.sort_by_key(|event| std::cmp::Reverse(event.created_at));
    Ok(page)
}
