//! Highlight Detail Viewer (NIP-84 Kind 9802)
//!
//! Displays a full highlight card with NIP-22 comment thread, and discovers
//! sibling community highlights from the same source across Articles (`#a`),
//! Events (`#e`), Web URLs (cleaned `#r`), and NIP-73 Works/Scripture (`#i`).
use crate::components::viewers::{CommentThreadSection, ViewerShell};
use crate::components::HighlightCard;
use crate::hooks::{
    use_comment_thread, use_mute_block_cache, use_stale_guard, use_viewer_event, ViewerEventRef,
};
use crate::routes::Route;
use crate::utils::nip84::{self, Highlight};
use dioxus::prelude::*;
use nostr_sdk::prelude::Event as NostrEvent;

#[component]
pub fn HighlightViewer(
    note_id: String,
    #[props(default = None)] prefetched_event: Option<NostrEvent>,
) -> Element {
    let viewer = use_viewer_event(Some(ViewerEventRef::EventId(note_id)), prefetched_event);
    let mut related_highlights = use_signal(Vec::<Highlight>::new);
    let mut loading_related = use_signal(|| false);
    let related_guard = use_stale_guard();

    let thread = use_comment_thread(use_memo(move || {
        viewer.event.read().as_ref().map(|event| event.id)
    }));
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();

    // Load sibling community highlights for the same source (scripture, article, event, URL, or NIP-73 ID)
    use_effect(move || {
        let maybe_ev = viewer.event.read().clone();
        let stamp = related_guard.bump();
        let Some(ev) = maybe_ev else {
            related_highlights.set(Vec::new());
            return;
        };
        let Some(parsed) = nip84::parse_highlight_trusted(&ev) else {
            related_highlights.set(Vec::new());
            return;
        };
        let current_id = ev.id;

        loading_related.set(true);
        spawn(async move {
            let fetched = if let Some(ref sref) = parsed.scripture_ref {
                let mut ext_ids = vec![sref.chapter_external_id()];
                if let Some(v) = sref.first_verse() {
                    match sref {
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
                nip84::fetch_highlights_by_external_ids_and_urls(&ext_ids, &legacy_urls, 25).await
            } else {
                nip84::fetch_highlights_for_source(&parsed.source, &parsed.external_ids, 25).await
            };

            if related_guard.is_stale(stamp) {
                return;
            }
            loading_related.set(false);
            if let Ok(items) = fetched {
                let filtered: Vec<Highlight> = items
                    .into_iter()
                    .filter(|h| h.event.id != current_id)
                    .take(10)
                    .collect();
                related_highlights.set(filtered);
            }
        });
    });

    let is_scripture = viewer
        .event
        .read()
        .as_ref()
        .and_then(nip84::parse_highlight_trusted)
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
        (
            Route::Highlights {
                source: None,
                tag: None,
            },
            "Back to Highlights".to_string(),
        )
    };
    #[cfg(not(feature = "scripture"))]
    let (back_to, back_label) = {
        let _ = is_scripture;
        (
            Route::Highlights {
                source: None,
                tag: None,
            },
            "Back to Highlights".to_string(),
        )
    };

    let related = related_highlights.read().clone();
    let is_loading_related = *loading_related.read();
    let related_heading = if is_scripture {
        "More Community Reflections on This Passage"
    } else {
        "More Community Highlights from This Source"
    };

    let content = viewer.event.read().clone().map(|event| {
        let root = event.clone();
        rsx! {
            div { class: "p-4 border-b border-border",
                HighlightCard {
                    event,
                    show_wot_cue: true,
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
                        "{related_heading}"
                    }
                    if is_loading_related && related.is_empty() {
                        div { class: "text-xs text-muted-foreground py-3",
                            "Finding related highlights..."
                        }
                    } else {
                        div { class: "space-y-3",
                            for rel in related.iter() {
                                HighlightCard {
                                    key: "{rel.event.id}",
                                    event: rel.event.clone(),
                                    compact_context: true,
                                    show_wot_cue: true,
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
            not_found_picture: String::new(),
            on_retry: Some(viewer.refresh),
            loading: viewer.loading,
            error: viewer.error,
            content,
        }
    }
}
