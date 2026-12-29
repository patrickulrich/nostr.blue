//! The stories rail: horizontal circle rail above the photos feed.
//!
//! Merges public stories and E2E-encrypted Close Friends stories, uses O(1)
//! `HashSet` seen checks, draws emerald Close Friends arcs + mini star badges,
//! and orders unseen creators first.

use crate::components::icons::{PlusIcon, StarFilledIcon};
use crate::stores::stories_store::{self, loader, seen, StoryGroup};
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;

use super::avatar::{StoryAuthorName, StoryAvatar};
use super::ring::{RingSegment, StoryRing};
use super::viewer::StoryViewer;

/// One render-ready circle of the rail.
struct RailEntry {
    author: String,
    is_own: bool,
    has_close_friends: bool,
    segments: Vec<RingSegment>,
    gradient_id: String,
}

#[component]
pub fn StoriesRail() -> Element {
    let mut open = use_signal(|| None::<usize>);
    let mut ticker_spawned = use_signal(|| false);

    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    let contacts_version = *nostr_client::CONTACTS_VERSION.read();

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
            if !client_initialized || (has_signer && !relays_applied) {
                return;
            }
            spawn(loader::refresh_stories());
        },
    ));

    let me = auth_store::get_pubkey();
    let blocked = crate::hooks::use_mute_block_cache().1;
    let seen_set = seen::seen_set_tracked();
    let is_seen = |id: &str| seen_set.contains(id);

    // Merged public + active Close Friends stories (already expiry-filtered).
    let groups: Vec<StoryGroup> = stories_store::merged_story_groups()
        .into_iter()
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
        .map(|(i, group)| {
            let has_close_friends = group.stories.iter().any(|s| s.is_private);
            RailEntry {
                author: group.author.clone(),
                is_own: Some(group.author.as_str()) == me.as_deref(),
                has_close_friends,
                segments: group
                    .stories
                    .iter()
                    .map(|s| {
                        if is_seen(&s.id) {
                            RingSegment::Seen
                        } else if s.is_private {
                            RingSegment::CloseFriends
                        } else {
                            RingSegment::Unseen
                        }
                    })
                    .collect(),
                gradient_id: format!("story-ring-grad-{i}"),
            }
        })
        .collect();
    let can_post = model.can_post;
    let has_own = model.own.is_some();
    let add_key = format!("story-add-{has_own}");
    let me_key = me.clone().unwrap_or_default();

    rsx! {
        div {
            class: "overflow-x-auto flex items-start gap-2 scrollbar-hide",
            if can_post {
                for _ in std::iter::once(()) {
                    div { key: "{add_key}",
                        button {
                            r#type: "button",
                            class: "flex flex-col items-center gap-1.5 px-1 shrink-0 group cursor-pointer",
                            onclick: move |_| {
                                navigator().push(crate::routes::Route::StoryNew {});
                            },
                            span {
                                class: "relative rounded-full p-[5px]",
                                StoryAvatar { pubkey: "{me_key}", size: 56 }
                                span {
                                    class: "absolute right-0.5 bottom-0.5 w-5 h-5 rounded-full \
                                            bg-primary text-primary-foreground flex items-center \
                                            justify-center border-2 border-background shadow-xs \
                                            group-hover:scale-105 transition-transform",
                                    PlusIcon { class: "w-3 h-3".to_string() }
                                }
                            }
                            span {
                                class: "text-[11px] leading-tight text-muted-foreground max-w-[66px] truncate",
                                if has_own { "New story" } else { "Add story" }
                            }
                        }
                    }
                }
            }
            for (idx, entry) in entries.iter().enumerate() {
                div { key: "{entry.author}",
                    button {
                        r#type: "button",
                        class: "flex flex-col items-center gap-1.5 px-1 shrink-0 group cursor-pointer",
                        aria_label: "Story",
                        onclick: move |_| {
                            open.set(Some(idx));
                            *crate::stores::back_navigation::STORY_VIEWER_OPEN.write() = true;
                        },
                        div { class: "relative",
                            StoryRing {
                                segments: entry.segments.clone(),
                                gradient_id: entry.gradient_id.clone(),
                                StoryAvatar { pubkey: "{entry.author}", size: 54 }
                            }
                            if entry.has_close_friends {
                                span {
                                    class: "absolute -right-0.5 bottom-0.5 w-4 h-4 rounded-full bg-emerald-500 text-white flex items-center justify-center border-2 border-background shadow-xs",
                                    title: "Close Friends story",
                                    StarFilledIcon { class: "w-2.5 h-2.5".to_string() }
                                }
                            }
                        }
                        span {
                            class: "text-[11px] leading-tight text-muted-foreground max-w-[66px] truncate",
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
