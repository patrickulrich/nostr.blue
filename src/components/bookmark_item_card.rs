//! Shared multi-kind card dispatcher for NIP-51 bookmarks (`kind 10003`) and
//! bookmark sets (`kind 30003`).
use crate::components::icons::{
    BookmarkIcon, ExternalLinkIcon, GlobeIcon, ListIcon, LockIcon, TrashIcon,
};
use crate::components::{
    ArticleCard, AuthorHeader, NoteCard, PhotoCard, PollCard, VideoCard, VoiceMessageCard,
    ZapPollCard,
};
use crate::hooks::use_author_metadata;
use crate::routes::Route;
use crate::utils::article_meta::{get_summary, get_title};
use crate::utils::event::tag_value;
use crate::utils::nips::nip19_urls::{note_route_id_with_kind, profile_route_id};
use crate::utils::nips::zap_poll::KIND_ZAP_POLL;
use crate::utils::format::format_relative_time_or;
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Kind};
use std::collections::HashSet;
use std::rc::Rc;

/// Content category for filtering saved bookmarks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BookmarkCategory {
    #[default]
    All,
    Notes,
    Articles,
    Media,
    PollsAndVoice,
    Other,
}

impl BookmarkCategory {
    pub const ALL_FILTERS: &'static [BookmarkCategory] = &[
        BookmarkCategory::All,
        BookmarkCategory::Notes,
        BookmarkCategory::Articles,
        BookmarkCategory::Media,
        BookmarkCategory::PollsAndVoice,
        BookmarkCategory::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BookmarkCategory::All => "All",
            BookmarkCategory::Notes => "Notes",
            BookmarkCategory::Articles => "Articles",
            BookmarkCategory::Media => "Media",
            BookmarkCategory::PollsAndVoice => "Polls & Voice",
            BookmarkCategory::Other => "Other",
        }
    }
}

/// Classify a hydrated Nostr event into its bookmark filter category.
pub fn classify_bookmark_event(event: &Event) -> BookmarkCategory {
    match event.kind.as_u16() {
        1 | 1111 | 9802 => BookmarkCategory::Notes,
        30023 => BookmarkCategory::Articles,
        20 | 21 | 22 | 34235 | 34236 => BookmarkCategory::Media,
        1068 | 1222 | 1244 => BookmarkCategory::PollsAndVoice,
        k if k == KIND_ZAP_POLL => BookmarkCategory::PollsAndVoice,
        _ => BookmarkCategory::Other,
    }
}

/// Human-readable kind badge label for fallback bookmark cards.
fn kind_badge_label(kind: Kind) -> String {
    match kind.as_u16() {
        31922 | 31923 => "Calendar Event".to_string(),
        30009 => "Badge".to_string(),
        39701 => "Web Bookmark".to_string(),
        30003 => "Bookmark Set".to_string(),
        30617 => "Repository".to_string(),
        30402 => "Listing".to_string(),
        30311 => "Live Stream".to_string(),
        36787 => "Music Track".to_string(),
        34139 => "Playlist".to_string(),
        other => format!("Kind {other}"),
    }
}

/// Build an internal app route for a fallback event card.
fn fallback_event_route(event: &Event) -> Route {
    if let Some(coord) = event.coordinate()
        && let Some(naddr) = crate::utils::event::build_naddr(
            coord.kind.as_u16(),
            &coord.public_key.to_hex(),
            coord.identifier.as_str(),
        )
    {
        return Route::AddressViewer { address: naddr };
    }
    Route::Note {
        note_id: note_route_id_with_kind(
            &event.id.to_hex(),
            Some(&event.pubkey.to_hex()),
            Some(event.kind),
        ),
        from_voice: None,
    }
}

/// Renders any hydrated bookmarked Nostr event using its native card component,
/// with an optional owner utility bar (visibility badge + Public/Private toggle,
/// Add to Collection, and Remove).
#[component]
pub fn BookmarkItemCard(
    event: Event,
    reference: String,
    #[props(default = false)] is_private: bool,
    #[props(default = false)] show_controls: bool,
    #[props(default)] on_toggle_visibility: Option<EventHandler<(String, bool)>>,
    #[props(default)] on_add_to_collection: Option<EventHandler<String>>,
    #[props(default)] on_remove: Option<EventHandler<String>>,
    #[props(default)] cached_muted_posts: Option<Rc<HashSet<String>>>,
    #[props(default)] cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default)] cached_muted_words: Option<Rc<HashSet<String>>>,
) -> Element {
    let ref_for_vis = reference.clone();
    let ref_for_col = reference.clone();
    let ref_for_rm = reference.clone();

    rsx! {
        div { class: "border-b border-border/70 last:border-b-0",
            if show_controls {
                div { class: "px-4 pt-2.5 pb-1 flex items-center justify-between gap-2 bg-muted/20",
                    div { class: "flex items-center gap-2 min-w-0",
                        if is_private {
                            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium bg-amber-500/12 text-amber-600 dark:text-amber-400 border border-amber-500/25",
                                LockIcon { class: "w-3 h-3".to_string() }
                                "Private"
                            }
                        } else {
                            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium bg-blue-500/10 text-blue-600 dark:text-blue-400 border border-blue-500/20",
                                GlobeIcon { class: "w-3 h-3".to_string() }
                                "Public"
                            }
                        }
                    }
                    div { class: "flex items-center gap-1 shrink-0",
                        if let Some(toggle_vis) = on_toggle_visibility {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2 py-1 rounded-lg text-[11px] font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                title: if is_private { "Move to public bookmarks" } else { "Move to private encrypted bookmarks" },
                                onclick: move |_| toggle_vis.call((ref_for_vis.clone(), !is_private)),
                                if is_private {
                                    GlobeIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { class: "hidden sm:inline", "Make Public" }
                                } else {
                                    LockIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { class: "hidden sm:inline", "Make Private" }
                                }
                            }
                        }
                        if let Some(add_col) = on_add_to_collection {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2 py-1 rounded-lg text-[11px] font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                title: "Add to a collection",
                                onclick: move |_| add_col.call(ref_for_col.clone()),
                                ListIcon { class: "w-3.5 h-3.5".to_string() }
                                span { class: "hidden sm:inline", "Collect" }
                            }
                        }
                        if let Some(rm) = on_remove {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2 py-1 rounded-lg text-[11px] font-medium text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                title: "Remove bookmark",
                                onclick: move |_| rm.call(ref_for_rm.clone()),
                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                span { class: "hidden sm:inline", "Remove" }
                            }
                        }
                    }
                }
            }

            {
                match event.kind.as_u16() {
                    1 | 1111 | 9802 => rsx! {
                        NoteCard {
                            event: event.clone(),
                            collapsible: true,
                            cached_muted_posts,
                            cached_blocked_users,
                            cached_muted_words,
                        }
                    },
                    30023 => rsx! {
                        div { class: "p-4",
                            ArticleCard {
                                event: event.clone(),
                                show_bookmark: true,
                            }
                        }
                    },
                    1068 => rsx! {
                        div { class: "p-4",
                            PollCard {
                                event: event.clone(),
                            }
                        }
                    },
                    k if k == KIND_ZAP_POLL => rsx! {
                        div { class: "p-4",
                            ZapPollCard {
                                event: event.clone(),
                            }
                        }
                    },
                    1222 | 1244 => rsx! {
                        VoiceMessageCard {
                            event: event.clone(),
                        }
                    },
                    20 => rsx! {
                        PhotoCard {
                            event: event.clone(),
                        }
                    },
                    21 | 22 | 34235 | 34236 => rsx! {
                        div { class: "p-4",
                            VideoCard {
                                event: event.clone(),
                            }
                        }
                    },
                    _ => rsx! {
                        FallbackBookmarkCard { event: event.clone() }
                    },
                }
            }
        }
    }
}

#[component]
fn FallbackBookmarkCard(event: Event) -> Element {
    let label = kind_badge_label(event.kind);
    let title = tag_value(&event, "title")
        .or_else(|| tag_value(&event, "name"))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| get_title(&event));
    let summary = get_summary(&event)
        .or_else(|| tag_value(&event, "description"))
        .or_else(|| {
            let trimmed = event.content.trim();
            (!trimmed.is_empty()).then(|| trimmed.chars().take(240).collect())
        });
    let dest = fallback_event_route(&event);
    let author_pk = event.pubkey.to_hex();
    let author_meta = use_author_metadata(author_pk.clone());
    let author_name = author_meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pk));
    let author_pic = author_meta.read().as_ref().and_then(|m| m.picture.clone());
    let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");

    rsx! {
        div { class: "p-4 space-y-2.5",
            AuthorHeader {
                pubkey: profile_route_id(&author_pk),
                name: author_name,
                picture: author_pic,
                subtitle: Some(rsx! {
                    span { class: "text-xs text-muted-foreground", "{rel_time}" }
                }),
                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium bg-muted text-muted-foreground shrink-0",
                    BookmarkIcon { class: "w-3 h-3".to_string() }
                    "{label}"
                }
            }
            if !title.trim().is_empty() && title != "Untitled" {
                h3 { class: "font-semibold text-base text-foreground line-clamp-2", "{title}" }
            }
            if let Some(desc) = summary {
                p { class: "text-sm text-muted-foreground line-clamp-3", "{desc}" }
            }
            div { class: "pt-1",
                Link {
                    to: dest,
                    class: "inline-flex items-center gap-1.5 text-xs font-semibold text-blue-500 hover:underline",
                    "Open item"
                    ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                }
            }
        }
    }
}
