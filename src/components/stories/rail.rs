//! The stories rail: the horizontal circle rail above the photos feed.
//!
//! The story button (your avatar with a plus) is always at the head for
//! anyone who can post; once you have published, a second circle shows your
//! own stories; after that come everyone else's, creators you have not
//! watched yet first. Every ring is divided into one part per story of the
//! last 24 hours — coloured parts are new, grey parts were watched.

use crate::stores::stories_store::{self, loader, seen, StoryGroup};
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;

use super::avatar::{StoryAvatar, StoryAuthorName};
use super::ring::{RingSegment, StoryRing};
use super::viewer::StoryViewer;

/// One render-ready circle of the rail.
struct RailEntry {
    author: String,
    is_own: bool,
    segments: Vec<RingSegment>,
    gradient_id: String,
}

#[component]
pub fn StoriesRail() -> Element {
    let mut open = use_signal(|| None::<usize>);
    let mut ticker_spawned = use_signal(|| false);

    // Reactive keys: the client gate, the signer/relay readiness gates, the
    // follow set, and the minute tick that makes expired rings vanish on
    // their own.
    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    let contacts_version = *nostr_client::CONTACTS_VERSION.read();
    let _tick = *stories_store::STORIES_TICK.read();

    use_effect(use_reactive(
        (
            &client_initialized,
            &has_signer,
            &relays_applied,
            &contacts_version,
        ),
        move |(client_initialized, has_signer, relays_applied, _contacts_version)| {
            seen::ensure_loaded();
            if !*ticker_spawned.read() {
                ticker_spawned.set(true);
                spawn(seen::expiry_ticker());
            }
            // On a cold start the first run precedes the client (same gate as
            // the photos feed below); the effect re-runs when it initializes.
            // Authenticated users also wait for their NIP-65 relays.
            if !client_initialized || (has_signer && !relays_applied) {
                return;
            }
            spawn(loader::refresh_stories());
        },
    ));

    let me = auth_store::get_pubkey();
    let blocked = crate::hooks::use_mute_block_cache().1;
    let seen_list = seen::SEEN_STORIES.read().clone();
    let is_seen = |id: &str| seen_list.iter().any(|s| s == id);

    let now = crate::platform::timestamp::now_secs();
    let groups: Vec<StoryGroup> = stories_store::STORIES
        .read()
        .iter()
        .map(|group| StoryGroup {
            author: group.author.clone(),
            stories: group
                .stories
                .iter()
                .filter(|s| !s.is_expired(now))
                .cloned()
                .collect(),
        })
        .filter(|group| {
            !group.stories.is_empty()
                && !blocked
                    .read()
                    .as_ref()
                    .map(|b| b.contains(&group.author))
                    .unwrap_or(false)
        })
        .collect();

    let model = stories_store::rail_model(groups, me.as_deref(), &is_seen);
    if !model.can_post && model.own.is_none() && model.others.is_empty() {
        return rsx! {};
    }

    let playlist = model.playlist();
    let playlist_for_viewer = playlist.clone();
    let entries: Vec<RailEntry> = playlist
        .iter()
        .enumerate()
        .map(|(i, group)| RailEntry {
            author: group.author.clone(),
            is_own: Some(group.author.as_str()) == me.as_deref(),
            segments: group
                .stories
                .iter()
                .map(|s| {
                    if is_seen(&s.id) {
                        RingSegment::Seen
                    } else {
                        RingSegment::Unseen
                    }
                })
                .collect(),
            gradient_id: format!("story-ring-grad-{i}"),
        })
        .collect();
    let can_post = model.can_post;
    let has_own = model.own.is_some();
    let add_key = format!("story-add-{has_own}");
    let me_key = me.clone().unwrap_or_default();

    rsx! {
        div {
            class: "border-b border-border bg-background overflow-x-auto \
                    flex gap-1 px-2 py-2.5 scrollbar-hide",
            if can_post {
                div { key: "{add_key}",
                    button {
                        class: "flex flex-col items-center gap-1 px-1.5 shrink-0",
                        onclick: move |_| {
                            navigator().push(crate::routes::Route::StoryNew {});
                        },
                        span {
                            class: "relative rounded-full",
                            StoryAvatar { pubkey: "{me_key}", size: 56 }
                            span {
                                class: "absolute -right-0.5 -bottom-0.5 w-5 h-5 rounded-full \
                                        bg-primary text-primary-foreground flex items-center \
                                        justify-center border-2 border-background",
                                svg {
                                    "aria-hidden": "true",
                                    class: "w-3 h-3",
                                    view_box: "0 0 24 24",
                                    fill: "none",
                                    stroke: "currentColor",
                                    stroke_width: "3",
                                    stroke_linecap: "round",
                                    path { d: "M12 5v14M5 12h14" }
                                }
                            }
                        }
                        span {
                            class: "text-[11px] leading-tight text-muted-foreground max-w-[64px] truncate",
                            if has_own { "New story" } else { "Your story" }
                        }
                    }
                }
            }
            for (idx, entry) in entries.iter().enumerate() {
                div { key: "{entry.author}",
                    button {
                        class: "flex flex-col items-center gap-1 px-1.5 shrink-0",
                        aria_label: "Story",
                        onclick: move |_| {
                            open.set(Some(idx));
                            *crate::stores::back_navigation::STORY_VIEWER_OPEN.write() = true;
                        },
                        StoryRing {
                            segments: entry.segments.clone(),
                            gradient_id: entry.gradient_id.clone(),
                            StoryAvatar { pubkey: "{entry.author}", size: 54 }
                        }
                        span {
                            class: "text-[11px] leading-tight text-muted-foreground max-w-[64px] truncate",
                            if entry.is_own {
                                "Your story"
                            } else {
                                StoryAuthorName { pubkey: "{entry.author}" }
                            }
                        }
                    }
                }
            }
        }
        if let Some(index) = *open.read() {
            StoryViewer {
                groups: playlist_for_viewer,
                start_group: index,
                on_close: move |_| {
                    open.set(None);
                    *crate::stores::back_navigation::STORY_VIEWER_OPEN.write() = false;
                },
            }
        }
    }
}
