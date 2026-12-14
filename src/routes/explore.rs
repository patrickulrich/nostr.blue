//! Explore/Discover Page
//!
//! Displays a feed of notes recommended by a Data Vending Machine (DVM).
//! Users can select which DVM provider to use via a gear icon.
use crate::components::{ClientInitializing, DvmSelectorModal, NoteCard};
use crate::hooks::use_mute_block_cache;
use crate::services::aggregation::{
    fetch_interaction_counts_batch, stream_interaction_counts, InteractionCounts,
    InteractionStreamHandle,
};
use crate::stores::dvm_store::{
    DVM_FEED_ERROR, DVM_FEED_EVENTS, DVM_FEED_LOADING, DVM_PROVIDERS, SELECTED_DVM_PROVIDER,
};
use crate::stores::{dvm_store, nostr_client};
use dioxus::prelude::*;
use nostr::key::PublicKey;
use std::collections::HashMap;
use std::time::Duration;
/// Main Explore page component - DVM-powered content discovery
#[component]
pub fn Explore() -> Element {
    let mut show_selector = use_signal(|| false);
    let mut refresh_trigger = use_signal(|| 0);
    let mut interaction_counts = use_signal(HashMap::<String, InteractionCounts>::new);
    let mut interactions_loaded = use_signal(|| false);
    let mut interaction_stream_handle = use_signal(|| None::<InteractionStreamHandle>);
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let feed_loading = *DVM_FEED_LOADING.read();
    let feed_error = DVM_FEED_ERROR.read().clone();
    let feed_events = DVM_FEED_EVENTS.read().clone();
    let selected_provider = *SELECTED_DVM_PROVIDER.read();
    use_effect(move || {
        let _ = refresh_trigger.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        if let Some(handle) = interaction_stream_handle.write().take() {
            spawn(async move {
                log::info!("Cleaning up interaction stream subscription due to refresh");
                handle.unsubscribe().await;
            });
        }
        interactions_loaded.set(false);
        spawn(async move {
            if let Err(e) = dvm_store::discover_content_dvms().await {
                log::error!("Failed to discover DVMs: {}", e);
            }
        });
        let provider = *SELECTED_DVM_PROVIDER.peek();
        spawn(async move {
            if let Err(e) = dvm_store::request_content_feed(provider).await {
                log::error!("Failed to request content feed: {}", e);
            }
        });
    });
    use_effect(move || {
        let events = DVM_FEED_EVENTS.read().clone();
        if events.is_empty() {
            return;
        }
        if *interactions_loaded.peek() {
            return;
        }
        spawn(async move {
            let event_ids: Vec<_> = events.iter().map(|e| e.id).collect();
            match fetch_interaction_counts_batch(event_ids.clone(), Duration::from_secs(5)).await {
                Ok(counts) => {
                    interaction_counts.set(counts);
                    interactions_loaded.set(true);
                    if let Ok(handle) =
                        stream_interaction_counts(event_ids, interaction_counts, Some(600)).await
                    {
                        interaction_stream_handle.set(Some(handle));
                    }
                }
                Err(e) => {
                    log::error!("Failed to fetch interaction counts: {}", e);
                }
            }
        });
    });
    let current_provider_name = {
        let providers = DVM_PROVIDERS.read();
        if let Some(pubkey) = selected_provider {
            providers
                .iter()
                .find(|p| p.pubkey == pubkey)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "Selected DVM".to_string())
        } else {
            "Default DVM".to_string()
        }
    };
    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-20 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "px-4 py-3 flex items-center justify-between",
                    div {
                        h2 { class: "text-xl font-bold", "Explore" }
                        p { class: "text-sm text-muted-foreground",
                            "Powered by {current_provider_name}"
                        }
                    }
                    div { class: "flex items-center gap-2",
                        button {
                            class: "p-2 hover:bg-accent rounded-full transition disabled:opacity-50",
                            disabled: feed_loading,
                            onclick: move |_| {
                                dvm_store::clear_feed();
                                let next = *refresh_trigger.peek() + 1;
                                refresh_trigger.set(next);
                            },
                            title: "Refresh feed",
                            if feed_loading {
                                span { class: "inline-block w-5 h-5 border-2 border-current border-t-transparent rounded-full animate-spin" }
                            } else {
                                "🔄"
                            }
                        }
                        button {
                            class: "p-2 hover:bg-accent rounded-full transition",
                            onclick: move |_| show_selector.set(true),
                            title: "Select DVM provider",
                            "⚙️"
                        }
                    }
                }
            }
            if !*nostr_client::CLIENT_INITIALIZED.read() {
                ClientInitializing {}
            } else if feed_loading && feed_events.is_empty() {
                div { class: "flex flex-col items-center justify-center py-20 gap-4",
                    span { class: "inline-block w-8 h-8 border-2 border-blue-500 border-t-transparent rounded-full animate-spin" }
                    p { class: "text-muted-foreground", "Requesting content from DVM..." }
                }
            } else if let Some(error) = feed_error {
                div { class: "p-6 text-center",
                    div { class: "max-w-md mx-auto",
                        div { class: "text-4xl mb-4", "⚠️" }
                        h3 { class: "text-lg font-semibold mb-2", "Failed to load feed" }
                        p { class: "text-muted-foreground text-sm mb-4", "{error}" }
                        button {
                            class: "px-4 py-2 bg-blue-500 text-white rounded-lg hover:bg-blue-600 transition",
                            onclick: move |_| {
                                dvm_store::clear_feed();
                                let next = *refresh_trigger.peek() + 1;
                                refresh_trigger.set(next);
                            },
                            "Try Again"
                        }
                    }
                }
            } else if feed_events.is_empty() {
                div { class: "p-6 text-center",
                    div { class: "max-w-md mx-auto",
                        div { class: "text-6xl mb-4", "🔍" }
                        h3 { class: "text-lg font-semibold mb-2", "No content yet" }
                        p { class: "text-muted-foreground text-sm",
                            "The DVM hasn't returned any content. Try selecting a different provider or refreshing."
                        }
                    }
                }
            } else {
                div { class: "divide-y divide-border",
                    {
                        let mut spam_window =
                            nostrblue_protocol::anti_spam::DuplicateSpamWindow::default();
                        let clean_events: Vec<_> = feed_events
                            .iter()
                            .filter(|event| {
                                let pk = event.pubkey.to_hex();
                                let trusted = nostr_client::is_following_cached(&pk)
                                    || crate::stores::social::wot_store::is_known_or_trusted(&pk);
                                nostrblue_protocol::anti_spam::classify_spam(
                                    event,
                                    trusted,
                                    &mut spam_window,
                                ) == nostrblue_protocol::anti_spam::SpamVerdict::Clean
                            })
                            .map(|event| {
                                let event_id = event.id.to_hex();
                                let counts = interaction_counts.read().get(&event_id).cloned();
                                (event_id, counts, event.clone())
                            })
                            .collect();
                        rsx! {
                            for (event_id, precomputed_counts, event) in clean_events {
                                NoteCard {
                                    key: "{event_id}",
                                    event,
                                    precomputed_counts,
                                    collapsible: true,
                                    cached_muted_posts: cached_muted_posts.read().clone(),
                                    cached_blocked_users: cached_blocked_users.read().clone(),
                                    cached_muted_words: cached_muted_words.read().clone(),
                                }
                            }
                        }
                    }
                }
            }
            if *show_selector.read() {
                DvmSelectorModal {
                    on_close: move |_| show_selector.set(false),
                    on_select: move |pubkey: Option<PublicKey>| {
                        dvm_store::set_selected_provider(pubkey);
                        show_selector.set(false);
                        dvm_store::clear_feed();
                        let next = *refresh_trigger.peek() + 1;
                        refresh_trigger.set(next);
                    },
                }
            }
        }
    }
}
