use super::catalog::SettingsCategory;
use super::shell::SettingsShell;
use crate::components::icons::{AlertTriangleIcon, EyeOffIcon, TagIcon, TrashIcon};
use crate::components::{
    SettingsCountBadge, SettingsNavRow, SettingsSectionCard, SettingsTone,
};
use crate::hooks::{use_nostr_resource, NostrResourceState};
use crate::routes::Route;
use crate::stores::nostr_client;
use dioxus::prelude::*;
use nostr_sdk::prelude::{EventId, Filter};
use std::collections::HashMap;

#[derive(Clone, PartialEq)]
struct MutedPostsData {
    ids: Vec<String>,
    snippets: HashMap<String, String>,
}

#[component]
pub fn SettingsMuted() -> Element {
    let muted_posts = use_nostr_resource(move || async move {
        let ids = nostr_client::get_muted_posts()
            .await
            .map_err(|e| format!("Failed to load muted posts: {}", e))?;
        let mut snippets = HashMap::new();
        let parsed_ids: Vec<EventId> = ids
            .iter()
            .filter_map(|id| EventId::from_hex(id).ok())
            .collect();
        if !parsed_ids.is_empty()
            && let Ok(events) = nostr_client::query_db(
                Filter::new().ids(parsed_ids).limit(200),
            )
            .await
        {
            for ev in events {
                let text: String = ev
                    .content
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if !text.is_empty() {
                    snippets.insert(ev.id.to_hex(), text);
                }
            }
        }
        Ok(MutedPostsData { ids, snippets })
    });
    let mut muted_list = use_signal(Vec::<String>::new);
    let mut post_snippets = use_signal(HashMap::<String, String>::new);
    {
        let state = muted_posts.state();
        use_effect(move || {
            if let NostrResourceState::Loaded(data) = &*state.read() {
                muted_list.set(data.ids.clone());
                post_snippets.set(data.snippets.clone());
            }
        });
    }
    let handle_unmute = move |event_id: String| {
        let event_id_clone = event_id.clone();
        spawn(async move {
            match nostr_client::unmute_post(event_id).await {
                Ok(_) => {
                    log::info!("Post unmuted successfully");
                    muted_list.with_mut(|posts| {
                        posts.retain(|p| p != &event_id_clone);
                    });
                }
                Err(e) => {
                    log::error!("Failed to unmute post: {}", e);
                }
            }
        });
    };

    let muted_words = use_nostr_resource(move || async move {
        nostr_client::get_muted_words()
            .await
            .map_err(|e| format!("Failed to load muted words: {}", e))
    });
    let mut words_list = use_signal(Vec::<String>::new);
    {
        let state = muted_words.state();
        use_effect(move || {
            if let NostrResourceState::Loaded(data) = &*state.read() {
                words_list.set(data.clone());
            }
        });
    }
    let mut new_word = use_signal(String::new);
    let handle_add_word = move || {
        let word = new_word.read().trim().to_string();
        if word.is_empty() {
            return;
        }
        let word_clone = word.clone();
        let word_for_list = word.clone();
        spawn(async move {
            match nostr_client::mute_word(word_clone).await {
                Ok(_) => {
                    log::info!("Word muted successfully");
                    new_word.set(String::new());
                    words_list.with_mut(|words| {
                        words.push(word_for_list);
                    });
                }
                Err(e) => {
                    log::error!("Failed to mute word: {}", e);
                }
            }
        });
    };
    let handle_remove_word = move |word: String| {
        let word_clone = word.clone();
        spawn(async move {
            match nostr_client::unmute_word(word).await {
                Ok(_) => {
                    log::info!("Word unmuted successfully");
                    words_list.with_mut(|words| {
                        words.retain(|w| w.to_lowercase() != word_clone.to_lowercase());
                    });
                }
                Err(e) => {
                    log::error!("Failed to unmute word: {}", e);
                }
            }
        });
    };

    let words_count = words_list.read().len();
    let posts_count = muted_list.read().len();

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::TrustSafety,
            page_title: "Muted Content".to_string(),
            page_subtitle: Some("Hidden words, muted threads, and subscribed mute sets".to_string()),
            back_to: Some(Route::SettingsSafety {}),

            // 1. Muted Words
            SettingsSectionCard {
                title: "Hidden Words & Phrases".to_string(),
                description: Some("Notes and notifications containing these case-insensitive words are hidden automatically across feeds and OS alerts.".to_string()),
                protocol_tag: Some("NIP-51 · Kind 10000".to_string()),
                icon: Some(rsx! { TagIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Amber,
                header_action: (words_count > 0).then(|| rsx! {
                    SettingsCountBadge { count: words_count }
                }),

                match &*muted_words.state().read() {
                    NostrResourceState::Initializing | NostrResourceState::Loading => rsx! {
                        div { class: "py-8 text-center space-y-2.5",
                            div { class: "animate-spin rounded-full h-6 w-6 border-2 border-blue-500 border-t-transparent mx-auto" }
                            p { class: "text-xs text-muted-foreground", "Loading muted words..." }
                        }
                    },
                    NostrResourceState::AuthRequired => rsx! {
                        div { class: "py-8 text-center",
                            p { class: "text-sm text-muted-foreground", "Sign in to manage muted words." }
                        }
                    },
                    NostrResourceState::Error(e) => rsx! {
                        div { class: "p-3.5 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "{e}" }
                        }
                    },
                    NostrResourceState::Loaded(_) => rsx! {
                        div { class: "flex gap-2",
                            input {
                                r#type: "text",
                                class: "flex-1 px-3 py-2 rounded-xl bg-background border border-border text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                placeholder: "Add a word or phrase to hide...",
                                value: "{new_word}",
                                oninput: move |e: Event<FormData>| new_word.set(e.value()),
                                onkeydown: move |e: KeyboardEvent| {
                                    if e.key() == Key::Enter {
                                        e.prevent_default();
                                        handle_add_word();
                                    }
                                },
                            }
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold transition whitespace-nowrap cursor-pointer",
                                onclick: move |_| handle_add_word(),
                                "Add"
                            }
                        }

                        if words_list.read().is_empty() {
                            div { class: "py-6 text-center text-xs text-muted-foreground",
                                "No hidden words yet. Add words or phrases above to filter them from feeds and notifications."
                            }
                        } else {
                            div { class: "flex flex-wrap gap-2 pt-1",
                                for word in words_list.read().iter() {
                                    {
                                        let w_rm = word.clone();
                                        rsx! {
                                            div {
                                                key: "{word}",
                                                class: "inline-flex items-center gap-1.5 pl-3 pr-2 py-1.5 rounded-full bg-muted/60 border border-border/70 text-xs font-medium text-foreground",
                                                span { "{word}" }
                                                button {
                                                    r#type: "button",
                                                    title: "Remove muted word",
                                                    class: "p-0.5 rounded-full text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                    onclick: move |_| handle_remove_word(w_rm.clone()),
                                                    TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                }
            }

            // 2. Muted Posts / Threads
            SettingsSectionCard {
                title: "Muted Posts & Threads".to_string(),
                description: Some("Muted notes and replies to those threads are hidden from your feeds and notifications.".to_string()),
                icon: Some(rsx! { EyeOffIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Neutral,
                header_action: (posts_count > 0).then(|| rsx! {
                    SettingsCountBadge { count: posts_count }
                }),

                match &*muted_posts.state().read() {
                    NostrResourceState::Initializing | NostrResourceState::Loading => rsx! {
                        div { class: "py-8 text-center space-y-2.5",
                            div { class: "animate-spin rounded-full h-6 w-6 border-2 border-blue-500 border-t-transparent mx-auto" }
                            p { class: "text-xs text-muted-foreground", "Loading muted posts..." }
                        }
                    },
                    NostrResourceState::AuthRequired => rsx! {
                        div { class: "py-8 text-center",
                            p { class: "text-sm text-muted-foreground", "Sign in to manage muted posts." }
                        }
                    },
                    NostrResourceState::Error(e) => rsx! {
                        div { class: "p-3.5 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "{e}" }
                        }
                    },
                    NostrResourceState::Loaded(_) if muted_list.read().is_empty() => rsx! {
                        div { class: "py-6 text-center text-xs text-muted-foreground",
                            "No muted posts. Posts you mute or report from the note menu will appear here."
                        }
                    },
                    NostrResourceState::Loaded(_) => rsx! {
                        div { class: "divide-y divide-border/60 rounded-xl border border-border/60 overflow-hidden",
                            for event_id in muted_list.read().iter() {
                                {
                                    let snippet = post_snippets.read().get(event_id).cloned();
                                    let note_bech32 = crate::utils::nips::nip19_urls::note_route_id(event_id, None);
                                    let short_note = if note_bech32.len() > 26 {
                                        format!("{}...{}", &note_bech32[..14], &note_bech32[note_bech32.len() - 8..])
                                    } else {
                                        note_bech32.clone()
                                    };
                                    let eid_btn = event_id.clone();
                                    rsx! {
                                        div {
                                            key: "{event_id}",
                                            class: "p-3.5 flex items-center justify-between gap-3 bg-background hover:bg-accent/40 transition",
                                            Link {
                                                to: Route::AddressViewer {
                                                    address: note_bech32,
                                                },
                                                class: "min-w-0 flex-1 group space-y-0.5",
                                                if let Some(ref text) = snippet {
                                                    p { class: "text-sm text-foreground group-hover:underline line-clamp-1",
                                                        "{text}"
                                                    }
                                                }
                                                div { class: "font-mono text-xs text-muted-foreground truncate",
                                                    "{short_note}"
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition shrink-0 cursor-pointer",
                                                onclick: move |_| handle_unmute(eid_btn.clone()),
                                                "Unmute"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                }
            }

            // 3. Subscribed Community Mute Sets bridge
            SettingsNavRow {
                to: Route::Lists {},
                title: "Subscribed Community Mute Sets".to_string(),
                subtitle: Some("Browse and manage shared NIP-51 word mute packs (kinds 30029 / 10026) in Lists".to_string()),
                icon: Some(rsx! { TagIcon { class: "w-4 h-4".to_string() } }),
                tone: SettingsTone::Neutral,
            }
        }
    }
}
