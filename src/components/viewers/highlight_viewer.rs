//! Highlight Detail Viewer (NIP-84 Kind 9802)
//!
//! Displays a full highlight card with NIP-22 comment thread, and — when the
//! highlight references a Bible or Quran passage — discovers other community
//! reflections on the same passage via NIP-73 `i` tags.
use crate::components::viewers::{CommentThreadSection, ViewerShell};
use crate::components::HighlightCard;
use crate::hooks::{use_comment_thread, use_mute_block_cache, use_stale_guard};
use crate::routes::Route;
use crate::stores::nostr_client;
use crate::utils::nip84::{self, Highlight};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event as NostrEvent, EventId, Filter, Kind};
use std::time::Duration;

async fn fetch_highlight_by_id(event_id: EventId) -> Result<Option<NostrEvent>, String> {
    let filter = Filter::new()
        .id(event_id)
        .kind(Kind::Custom(nip84::KIND_HIGHLIGHT))
        .limit(1);
    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to fetch highlight: {}", e))?;
    Ok(events.into_iter().next())
}

#[component]
pub fn HighlightViewer(
    note_id: String,
    #[props(default = None)] prefetched_event: Option<NostrEvent>,
) -> Element {
    let mut highlight_event = use_signal(|| prefetched_event.clone());
    let mut loading = use_signal(|| prefetched_event.is_none());
    let mut error = use_signal(|| None::<String>);
    let mut related_highlights = use_signal(Vec::<Highlight>::new);
    let mut loading_related = use_signal(|| false);
    let fetch_guard = use_stale_guard();
    let related_guard = use_stale_guard();

    let thread = use_comment_thread(use_memo(move || {
        highlight_event.read().clone().map(|event| event.id)
    }));
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();

    use_effect(use_reactive!(|note_id, prefetched_event| {
        if let Some(ev) = prefetched_event {
            highlight_event.set(Some(ev));
            loading.set(false);
            error.set(None);
            return;
        }
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let stamp = fetch_guard.bump();
        let id_str = note_id.clone();
        spawn(async move {
            loading.set(true);
            error.set(None);
            match crate::utils::nips::nip19::parse_event_id(&id_str) {
                Some(parsed) => match fetch_highlight_by_id(parsed.event_id).await {
                    Ok(Some(event)) => {
                        if !fetch_guard.is_stale(stamp) {
                            highlight_event.set(Some(event));
                            loading.set(false);
                        }
                    }
                    Ok(None) => {
                        if !fetch_guard.is_stale(stamp) {
                            error.set(Some("Highlight not found".to_string()));
                            loading.set(false);
                        }
                    }
                    Err(e) => {
                        if !fetch_guard.is_stale(stamp) {
                            error.set(Some(e));
                            loading.set(false);
                        }
                    }
                },
                None => {
                    if !fetch_guard.is_stale(stamp) {
                        error.set(Some("Invalid highlight ID".to_string()));
                        loading.set(false);
                    }
                }
            }
        });
    }));

    // Load related community highlights for the same scripture passage
    use_effect(move || {
        let maybe_ev = highlight_event.read().clone();
        let stamp = related_guard.bump();
        let Some(ev) = maybe_ev else {
            related_highlights.set(Vec::new());
            return;
        };
        let Some(parsed) = nip84::parse_highlight(&ev) else {
            related_highlights.set(Vec::new());
            return;
        };
        let Some(sref) = parsed.scripture_ref else {
            related_highlights.set(Vec::new());
            return;
        };
        let current_id = ev.id;
        let chapter_i = sref.chapter_external_id();
        let mut ext_ids = vec![chapter_i];
        if let Some(v) = sref.first_verse() {
            match &sref {
                nip84::ScriptureHighlightRef::Bible { book, chapter, .. } => {
                    ext_ids.push(nip84::bible_verse_i_tag(book, *chapter, v));
                }
                nip84::ScriptureHighlightRef::Quran { surah, .. } => {
                    ext_ids.push(nip84::quran_ayah_i_tag(*surah, v));
                }
            }
        }
        let legacy_urls: Vec<String> = parsed
            .source
            .as_url()
            .map(|u| vec![u.to_string()])
            .unwrap_or_default();

        loading_related.set(true);
        spawn(async move {
            let fetched = nip84::fetch_highlights_by_external_ids_and_urls(
                &ext_ids,
                &legacy_urls,
                25,
            )
            .await;
            if related_guard.is_stale(stamp) {
                return;
            }
            loading_related.set(false);
            if let Ok(items) = fetched {
                let filtered: Vec<Highlight> = items
                    .into_iter()
                    .filter(|h| h.event.id != current_id)
                    .take(8)
                    .collect();
                related_highlights.set(filtered);
            }
        });
    });

    let is_scripture = highlight_event
        .read()
        .as_ref()
        .and_then(nip84::parse_highlight)
        .is_some_and(|h| h.scripture_ref.is_some());

    #[cfg(feature = "scripture")]
    let (back_to, back_label) = if is_scripture {
        (
            Route::FaithHome {
                tab: Some("community".to_string()),
            },
            "Back to Faith".to_string(),
        )
    } else {
        (Route::Highlights {}, "Back to Highlights".to_string())
    };
    #[cfg(not(feature = "scripture"))]
    let (back_to, back_label) = {
        let _ = is_scripture;
        (Route::Highlights {}, "Back to Highlights".to_string())
    };

    let related = related_highlights.read().clone();
    let is_loading_related = *loading_related.read();

    let content = highlight_event.read().clone().map(|event| {
        let root = event.clone();
        rsx! {
            div { class: "p-4 border-b border-border",
                HighlightCard {
                    event,
                    replies_count: Some(thread.known_total()),
                    on_comment_created: move |comment_event: NostrEvent| {
                        thread.add.call(comment_event);
                    },
                }
            }
            CommentThreadSection {
                thread,
                root: root.clone(),
                reply_root: Some(root),
                cached_muted_posts: cached_muted_posts.read().clone(),
                cached_blocked_users: cached_blocked_users.read().clone(),
                cached_muted_words: cached_muted_words.read().clone(),
            }
            if is_loading_related || !related.is_empty() {
                section { class: "p-4 border-t border-border space-y-3",
                    h3 { class: "text-sm font-semibold text-foreground",
                        "More Community Reflections on This Passage"
                    }
                    if is_loading_related && related.is_empty() {
                        div { class: "text-xs text-muted-foreground py-3",
                            "Finding related reflections..."
                        }
                    } else {
                        div { class: "space-y-3",
                            for rel in related.iter() {
                                HighlightCard {
                                    key: "{rel.event.id}",
                                    event: rel.event.clone(),
                                    compact_context: true,
                                }
                            }
                        }
                    }
                }
            }
        }
    });

    rsx! {
        ViewerShell {
            back_to,
            back_label,
            title: "Highlight".to_string(),
            what: "highlight".to_string(),
            not_found_picture: "✨".to_string(),
            loading,
            error,
            content,
        }
    }
}
