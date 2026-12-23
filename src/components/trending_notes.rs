use crate::components::icons::{BarChartIcon, HeartIcon, MessageCircleIcon};
use crate::components::{SensitiveContent, UserAvatar, WotAuthorCue};
use crate::routes::Route;
use crate::services::trending::{get_trending_notes, truncate_content, TrendingNote};
use crate::stores::{nostr_client, profiles};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;

#[component]
pub fn TrendingNotes() -> Element {
    let mut trending_notes = use_signal(Vec::<TrendingNote>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| false);

    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        spawn(async move {
            loading.set(true);
            error.set(false);
            match get_trending_notes(Some(15)).await {
                Ok(notes) => {
                    let blocked_users = nostr_client::get_blocked_users().await.unwrap_or_default();
                    let muted_posts = nostr_client::get_muted_posts().await.unwrap_or_default();
                    let filtered_notes: Vec<TrendingNote> = notes
                        .into_iter()
                        .filter(|note| {
                            !blocked_users.contains(&note.event.pubkey)
                                && !muted_posts.contains(&note.event.id)
                        })
                        .take(10)
                        .collect();
                    trending_notes.set(filtered_notes.clone());
                    loading.set(false);
                    use crate::utils::profile_prefetch;
                    use nostr::key::PublicKey;
                    let pubkeys: Vec<PublicKey> = filtered_notes
                        .iter()
                        .filter_map(|note| PublicKey::from_hex(&note.event.pubkey).ok())
                        .collect();
                    if !pubkeys.is_empty() {
                        spawn(async move {
                            profile_prefetch::prefetch_pubkeys(pubkeys).await;
                        });
                    }
                }
                Err(e) => {
                    log::error!("Failed to fetch trending notes: {}", e);
                    error.set(true);
                    loading.set(false);
                }
            }
        });
    });

    rsx! {
        div { class: "border border-border/60 rounded-2xl bg-card shadow-xs overflow-hidden flex flex-col h-full",
            div { class: "px-4 py-3 border-b border-border/70 shrink-0 flex items-center gap-2",
                BarChartIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                h3 { class: "text-base font-bold tracking-tight text-foreground",
                    "Trending"
                }
                span { class: "text-xs text-muted-foreground ml-auto", "nostr.wine" }
            }
            div { class: "flex-1 overflow-y-auto scrollbar-minimal",
                if *loading.read() {
                    div { class: "divide-y divide-border/60",
                        for idx in 0..4 {
                            div { key: "tn-sk-{idx}", class: "px-4 py-3 flex gap-3 animate-pulse",
                                div { class: "w-9 h-9 rounded-full bg-muted shrink-0" }
                                div { class: "flex-1 space-y-2",
                                    div { class: "h-3 w-24 bg-muted rounded-full" }
                                    div { class: "h-3 w-full bg-muted/70 rounded-full" }
                                    div { class: "h-3 w-2/3 bg-muted/60 rounded-full" }
                                }
                            }
                        }
                    }
                } else if *error.read() {
                    div { class: "px-4 py-8 text-center text-sm text-muted-foreground",
                        "Trending API currently unavailable"
                    }
                } else if trending_notes.read().is_empty() {
                    div { class: "px-4 py-8 text-center text-sm text-muted-foreground",
                        "No trending posts right now"
                    }
                } else {
                    for note in trending_notes.read().iter() {
                        TrendingNoteItem { key: "{note.event.id}", note: note.clone() }
                    }
                }
            }
            if !*loading.read() && !*error.read() && !trending_notes.read().is_empty() {
                div { class: "border-t border-border/70 shrink-0",
                    Link {
                        to: Route::Trending { source: None },
                        class: "block w-full px-4 py-3 text-blue-600 dark:text-blue-400 hover:bg-accent/50 transition-colors text-left text-sm font-medium",
                        "Show more"
                    }
                }
            }
        }
    }
}

#[component]
fn TrendingNoteItem(note: TrendingNote) -> Element {
    let author_pubkey = note.event.pubkey.clone();
    let profile = profiles::get_profile_tracked(&author_pubkey);
    let note_id = &note.event.id;
    let note_bech32 = match nostr::event::EventId::from_hex(note_id) {
        Ok(id) => {
            use nostr::nips::nip19::ToBech32;
            id.to_bech32().unwrap_or_else(|_| note_id.clone())
        }
        Err(_) => note_id.clone(),
    };
    let author_name = profile
        .as_ref()
        .and_then(|prof| prof.display_name.clone().or_else(|| prof.name.clone()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format_npub_short(&author_pubkey));
    let picture = profile.as_ref().and_then(|prof| prof.picture.clone());
    let content_warning: Option<Option<String>> = note
        .event
        .tags
        .iter()
        .find(|t| t.first().map(|s| s.as_str()) == Some("content-warning"))
        .map(|t| t.get(1).cloned());
    let content = truncate_content(&note.event.content, 100);

    rsx! {
        Link {
            to: Route::AddressViewer {
                address: crate::utils::nips::nip19_urls::note_route_id(&note_bech32, Some(&author_pubkey)),
            },
            class: "block px-4 py-3 hover:bg-accent/50 transition-colors border-b border-border/60 last:border-0",
            div { class: "flex gap-3",
                UserAvatar {
                    picture,
                    name: author_name.clone(),
                    class: "w-9 h-9 rounded-full shrink-0".to_string(),
                    author_pubkey: Some(author_pubkey.clone()),
                }
                div { class: "flex-1 min-w-0",
                    div { class: "text-sm font-semibold text-foreground flex items-center gap-1.5 mb-1 min-w-0",
                        span { class: "truncate", "{author_name}" }
                        WotAuthorCue { author_pubkey: author_pubkey.clone() }
                    }
                    {
                        let content_el = rsx! {
                            div { class: "text-sm text-foreground/90 mb-2 line-clamp-2", "{content}" }
                        };
                        if let Some(reason) = content_warning {
                            rsx! { SensitiveContent { reason, {content_el} } }
                        } else {
                            content_el
                        }
                    }
                    if let Some(stats) = &note.stats {
                        div { class: "flex items-center gap-3 text-xs text-muted-foreground",
                            if let Some(reactions) = stats.reactions {
                                if reactions > 0 {
                                    span { class: "inline-flex items-center gap-1",
                                        HeartIcon { class: "w-3.5 h-3.5".to_string() }
                                        "{reactions}"
                                    }
                                }
                            }
                            if let Some(replies) = stats.replies {
                                if replies > 0 {
                                    span { class: "inline-flex items-center gap-1",
                                        MessageCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                        "{replies}"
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
