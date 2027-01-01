use super::catalog::SettingsCategory;
use super::shell::SettingsShell;
use crate::components::icons::{
    AlertTriangleIcon, EyeOffIcon, HashIcon, ShieldIcon, TagIcon, TrashIcon,
};
use crate::components::{
    SegmentedChoice, SettingsCountBadge, SettingsNavRow, SettingsSectionCard, SettingsSegmentedRow,
    SettingsTone,
};
use crate::hooks::{use_nostr_resource, NostrResourceState};
use crate::routes::Route;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{
    publish_verified_private_list_mutation, ListMutation,
};
use crate::stores::ui::settings_store::{self, SETTINGS};
use crate::stores::nostr_client;
use dioxus::prelude::*;
use nostr_sdk::prelude::{EventId, Filter, Kind, Tag};
use std::collections::HashMap;

fn normalize_muted_hashtag(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('#').trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

fn tag_matches_muted_hashtag(tag: &Tag, normalized_tag: &str) -> bool {
    tag.kind() == "t"
        && tag
            .content()
            .is_some_and(|v| v.trim().trim_start_matches('#').eq_ignore_ascii_case(normalized_tag))
}

async fn mute_hashtag(raw_tag: String) -> Result<String, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached. Sign in to update muted hashtags.".to_string());
    }
    let normalized = normalize_muted_hashtag(&raw_tag)
        .ok_or_else(|| "Enter a single hashtag without spaces (e.g. #spam).".to_string())?;
    let check_tag = normalized.clone();
    publish_verified_private_list_mutation(
        Kind::MuteList,
        None,
        ListMutation::add_tag_unless(Tag::hashtag(normalized.clone()), move |tag| {
            tag_matches_muted_hashtag(tag, &check_tag)
        }),
        QueueEventType::Mute,
    )
    .await
    .map_err(|e| e.to_string())?;
    nostr_client::invalidate_mute_block_cache();
    Ok(normalized)
}

async fn unmute_hashtag(raw_tag: String) -> Result<(), String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached. Sign in to update muted hashtags.".to_string());
    }
    let normalized = normalize_muted_hashtag(&raw_tag)
        .ok_or_else(|| "Hashtag cannot be empty.".to_string())?;
    publish_verified_private_list_mutation(
        Kind::MuteList,
        None,
        ListMutation::remove_where(move |tag| tag_matches_muted_hashtag(tag, &normalized)),
        QueueEventType::Mute,
    )
    .await
    .map_err(|e| e.to_string())?;
    nostr_client::invalidate_mute_block_cache();
    Ok(())
}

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

    let muted_hashtags = use_nostr_resource(move || async move {
        let mut tags: Vec<String> = nostr_client::get_mute_list_data()
            .await
            .map_err(|e| format!("Failed to load muted hashtags: {e}"))?
            .muted_hashtags
            .into_iter()
            .collect();
        tags.sort_unstable();
        Ok(tags)
    });
    let mut hashtags_list = use_signal(Vec::<String>::new);
    {
        let state = muted_hashtags.state();
        use_effect(move || {
            if let NostrResourceState::Loaded(data) = &*state.read() {
                hashtags_list.set(data.clone());
            }
        });
    }
    let mut new_hashtag = use_signal(String::new);
    let mut hashtag_error = use_signal(|| None::<String>);
    let handle_add_hashtag = move || {
        let mut new_hashtag = new_hashtag;
        let mut hashtag_error = hashtag_error;
        let mut hashtags_list = hashtags_list;
        let raw = new_hashtag.peek().clone();
        let Some(normalized) = normalize_muted_hashtag(&raw) else {
            if !raw.trim().is_empty() {
                hashtag_error.set(Some(
                    "Enter a single hashtag without spaces (e.g. #crypto).".to_string(),
                ));
            }
            return;
        };
        let already_present = hashtags_list
            .peek()
            .iter()
            .any(|t| t.eq_ignore_ascii_case(&normalized));
        if already_present {
            new_hashtag.set(String::new());
            hashtag_error.set(None);
            return;
        }
        hashtag_error.set(None);
        spawn(async move {
            match mute_hashtag(normalized).await {
                Ok(saved) => {
                    log::info!("Hashtag muted successfully: #{saved}");
                    new_hashtag.set(String::new());
                    hashtags_list.with_mut(|tags| {
                        if !tags.iter().any(|t| t.eq_ignore_ascii_case(&saved)) {
                            tags.push(saved);
                            tags.sort_unstable();
                        }
                    });
                }
                Err(e) => {
                    log::error!("Failed to mute hashtag: {e}");
                    hashtag_error.set(Some(e));
                }
            }
        });
    };
    let handle_remove_hashtag = move |tag: String| {
        let mut hashtag_error = hashtag_error;
        let mut hashtags_list = hashtags_list;
        let tag_clone = tag.clone();
        hashtag_error.set(None);
        spawn(async move {
            match unmute_hashtag(tag).await {
                Ok(()) => {
                    log::info!("Hashtag unmuted successfully");
                    hashtags_list.with_mut(|tags| {
                        tags.retain(|t| !t.eq_ignore_ascii_case(&tag_clone));
                    });
                }
                Err(e) => {
                    log::error!("Failed to unmute hashtag: {e}");
                    hashtag_error.set(Some(e));
                }
            }
        });
    };

    let settings = SETTINGS.read().clone();
    let words_count = words_list.read().len();
    let hashtags_count = hashtags_list.read().len();
    let posts_count = muted_list.read().len();

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::TrustSafety,
            page_title: "Muted Content".to_string(),
            page_subtitle: Some("Hidden words, muted hashtags, threads, and automated moderation filters".to_string()),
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

            // 2. Muted Hashtags (`#t`)
            SettingsSectionCard {
                title: "Muted Hashtags (#t)".to_string(),
                description: Some("Hide notes carrying these NIP-51 hashtag tags without muting ordinary words in prose.".to_string()),
                protocol_tag: Some("NIP-51 · Kind 10000".to_string()),
                icon: Some(rsx! { HashIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Amber,
                header_action: (hashtags_count > 0).then(|| rsx! {
                    SettingsCountBadge { count: hashtags_count }
                }),

                match &*muted_hashtags.state().read() {
                    NostrResourceState::Initializing | NostrResourceState::Loading => rsx! {
                        div { class: "py-8 text-center space-y-2.5",
                            div { class: "animate-spin rounded-full h-6 w-6 border-2 border-blue-500 border-t-transparent mx-auto" }
                            p { class: "text-xs text-muted-foreground", "Loading muted hashtags..." }
                        }
                    },
                    NostrResourceState::AuthRequired => rsx! {
                        div { class: "py-8 text-center",
                            p { class: "text-sm text-muted-foreground", "Sign in to manage muted hashtags." }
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
                                placeholder: "Add a #hashtag to mute (e.g. #airdrop)...",
                                value: "{new_hashtag}",
                                oninput: move |e: Event<FormData>| {
                                    new_hashtag.set(e.value());
                                    hashtag_error.set(None);
                                },
                                onkeydown: move |e: KeyboardEvent| {
                                    if e.key() == Key::Enter {
                                        e.prevent_default();
                                        handle_add_hashtag();
                                    }
                                },
                            }
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold transition whitespace-nowrap cursor-pointer",
                                onclick: move |_| handle_add_hashtag(),
                                "Add"
                            }
                        }
                        if let Some(ref err) = *hashtag_error.read() {
                            p { class: "text-xs text-destructive", "{err}" }
                        }
                        if hashtags_list.read().is_empty() {
                            div { class: "py-6 text-center text-xs text-muted-foreground",
                                "No muted hashtags yet. Add a #tag above to filter tagged notes across feeds."
                            }
                        } else {
                            div { class: "flex flex-wrap gap-2 pt-1",
                                for tag in hashtags_list.read().iter() {
                                    {
                                        let t_rm = tag.clone();
                                        rsx! {
                                            div {
                                                key: "ht-{tag}",
                                                class: "inline-flex items-center gap-1.5 pl-3 pr-2 py-1.5 rounded-full bg-muted/60 border border-border/70 text-xs font-medium text-foreground",
                                                span { "#{tag}" }
                                                button {
                                                    r#type: "button",
                                                    title: "Remove muted hashtag",
                                                    class: "p-0.5 rounded-full text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                    onclick: move |_| handle_remove_hashtag(t_rm.clone()),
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

            // 3. Automated Moderation & Bot Reply Controls
            SettingsSectionCard {
                title: "Automated Moderation Thresholds".to_string(),
                description: Some("Automatically collapse heavily reported posts and filter instant bot replies from untrusted accounts.".to_string()),
                protocol_tag: Some("NIP-56 · Anti-Spam".to_string()),
                icon: Some(rsx! { ShieldIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Emerald,

                div { class: "space-y-4",
                    SettingsSegmentedRow {
                        title: "Follow-Report Auto-Collapse Threshold".to_string(),
                        description: Some("Collapse posts reported via NIP-56 by this many distinct accounts you follow behind a tap-to-reveal shield.".to_string()),
                        options: vec![
                            SegmentedChoice::new("0", "Banner only"),
                            SegmentedChoice::new("1", "1+ follow"),
                            SegmentedChoice::new("2", "2+ follows"),
                            SegmentedChoice::new("3", "3+ follows"),
                            SegmentedChoice::new("5", "5+ follows"),
                        ],
                        selected: settings.follow_report_collapse_threshold.to_string(),
                        on_select: move |val: String| {
                            if let Ok(threshold) = val.parse::<u8>() {
                                spawn(async move {
                                    settings_store::update_follow_report_collapse_threshold(
                                        threshold,
                                    )
                                    .await;
                                });
                            }
                        },
                    }

                    div { class: "border-t border-border/60 pt-4",
                        SettingsSegmentedRow {
                            title: "Fast-Reply Bot Filter".to_string(),
                            description: Some("Hide replies from untrusted accounts posted faster than this window after the parent note (follows and WoT accounts are exempt).".to_string()),
                            options: vec![
                                SegmentedChoice::new("0", "Off"),
                                SegmentedChoice::new("3", "< 3s"),
                                SegmentedChoice::new("5", "< 5s"),
                                SegmentedChoice::new("10", "< 10s"),
                                SegmentedChoice::new("15", "< 15s"),
                            ],
                            selected: settings.hide_replies_faster_than_secs.to_string(),
                            on_select: move |val: String| {
                                if let Ok(secs) = val.parse::<u16>() {
                                    spawn(async move {
                                        settings_store::update_hide_replies_faster_than_secs(secs)
                                            .await;
                                    });
                                }
                            },
                        }
                    }
                }
            }

            // 4. Muted Posts / Threads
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
                                    let short_note = nostrblue_protocol::format::truncate_mid(&note_bech32, 14, 8, "...");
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

            // 5. Subscribed Community Mute Sets bridge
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_matches_muted_hashtags_case_insensitively() {
        assert_eq!(
            normalize_muted_hashtag("  #Bitcoin  "),
            Some("bitcoin".to_string())
        );
        assert_eq!(
            normalize_muted_hashtag("##NostrDev"),
            Some("nostrdev".to_string())
        );
        assert_eq!(normalize_muted_hashtag("   "), None);
        assert_eq!(normalize_muted_hashtag("#"), None);
        assert_eq!(normalize_muted_hashtag("two words"), None);

        let t_tag = Tag::hashtag("Bitcoin");
        assert!(tag_matches_muted_hashtag(&t_tag, "bitcoin"));
        assert!(!tag_matches_muted_hashtag(&t_tag, "nostr"));

        let word_tag = Tag::custom("word", ["bitcoin"]);
        assert!(!tag_matches_muted_hashtag(&word_tag, "bitcoin"));
    }
}
