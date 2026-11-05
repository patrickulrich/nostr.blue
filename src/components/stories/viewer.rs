//! Full-screen story viewer: progress bars, edge taps to go back and
//! forward, press-and-hold to pause, per-creator sequencing, auto-advance
//! to the next creator, opening at each creator's first unseen story.
//!
//! Photos play for five seconds; videos play to their end. Text stickers
//! render over the exact media rectangle and their `#hashtags` are tappable
//! (opening the hashtag page leaves the viewer behind).

use crate::components::stories::avatar::{StoryAvatar, StoryAuthorName};
use crate::components::stories::text_overlay::{StoryStageFrame, StoryTextSticker};
use crate::stores::stories_store::{seen, StoryGroup, STORIES_TICK};
use crate::utils::format::format_relative_time_or;
use dioxus::prelude::*;

const PHOTO_DURATION_MS: f64 = 5000.0;
const TICK_MS: u32 = 50;
/// A press longer than this is a pause, not a tap.
const HOLD_THRESHOLD_MS: u64 = 250;

#[component]
pub fn StoryViewer(
    groups: Vec<StoryGroup>,
    #[props(default = 0)] start_group: usize,
    on_close: EventHandler<()>,
) -> Element {
    if groups.is_empty() {
        return rsx! {};
    }
    let start_group = start_group.min(groups.len() - 1);

    let mut group_idx = use_signal(|| start_group);
    let first_unseen = groups
        .get(start_group)
        .map(|g| g.first_unseen(&|id| seen::has_seen(id)))
        .unwrap_or(0);
    let mut story_idx: Signal<usize> = use_signal(|| first_unseen);
    let mut progress = use_signal(|| 0.0f64);
    let mut paused = use_signal(|| false);
    let mut hold_ms = use_signal(|| 0u64);
    // Invalidates in-flight photo timers when the story changes.
    let mut generation = use_signal(|| 0u64);
    // Re-runs the story effect to replay the very first story.
    let mut run = use_signal(|| 0u64);

    let _ = *STORIES_TICK.read(); // expiry re-render key

    let groups_nav = groups.clone();
    let groups_timer = groups.clone();
    let groups_back = groups.clone();
    let forward: EventHandler<()> = EventHandler::new(move |(): ()| {
        let g = (*group_idx.read()).min(groups_nav.len() - 1);
        let s = (*story_idx.read()).min(groups_nav[g].stories.len().saturating_sub(1));
        if s + 1 < groups_nav[g].stories.len() {
            story_idx.set(s + 1);
        } else if g + 1 < groups_nav.len() {
            group_idx.set(g + 1);
            let next = groups_nav[g + 1].first_unseen(&|id| seen::has_seen(id));
            story_idx.set(next);
        } else {
            on_close.call(());
        }
    });
    let back: EventHandler<()> = EventHandler::new(move |(): ()| {
        let g = (*group_idx.read()).min(groups_back.len() - 1);
        let s = (*story_idx.read()).min(groups_back[g].stories.len().saturating_sub(1));
        if s > 0 {
            story_idx.set(s - 1);
        } else if g > 0 {
            group_idx.set(g - 1);
            let prev = groups_back[g - 1].first_unseen(&|id| seen::has_seen(id));
            story_idx.set(prev);
        } else {
            // First story of the first creator: play it again.
            run.with_mut(|r| *r += 1);
        }
    });

    // Story lifecycle: mark watched, reset progress, start the photo timer.
    let forward_for_timer = forward;
    let g_dep = *group_idx.read();
    let s_dep = *story_idx.read();
    let run_dep = *run.read();
    use_effect(use_reactive(
        (&g_dep, &s_dep, &run_dep),
        move |(g, s, _run): (usize, usize, u64)| {
            let Some(story) = groups_timer.get(g).and_then(|grp| grp.stories.get(s)) else {
                return;
            };
            seen::mark_seen(&story.id);
            progress.set(0.0);
            let this_generation = *generation.read() + 1;
            generation.set(this_generation);
            if !story.media.is_video {
                spawn(async move {
                    let mut elapsed = 0.0f64;
                    loop {
                        crate::platform::timer::sleep_ms(TICK_MS).await;
                        if *generation.read() != this_generation {
                            break;
                        }
                        if *paused.read() {
                            continue;
                        }
                        elapsed += f64::from(TICK_MS);
                        progress.set((elapsed / PHOTO_DURATION_MS).min(1.0));
                        if elapsed >= PHOTO_DURATION_MS {
                            forward_for_timer.call(());
                            break;
                        }
                    }
                });
            }
        }
    ));

    let g = (*group_idx.read()).min(groups.len() - 1);
    let group = &groups[g];
    let s = (*story_idx.read()).min(group.stories.len().saturating_sub(1));
    let story = &group.stories[s];

    // Press-and-hold pauses; the video element is told the same.
    let video_element_id = format!("story-video-{}", &story.id[..story.id.len().min(16)]);
    let is_video = story.media.is_video;
    let video_id_for_pause = video_element_id.clone();
    let paused_dep = *paused.read();
    use_effect(use_reactive(
        (&paused_dep, &g_dep, &s_dep),
        move |(is_paused, _g, _s): (bool, usize, usize)| {
            if !is_video {
                return;
            }
            let id = video_id_for_pause.clone();
            let action = if is_paused { "pause" } else { "play" };
            spawn(async move {
                let script = format!(
                    "const v=document.getElementById({id});if(v){{try{{v.{action}()}}catch(_){{}}}}",
                    id = serde_json::to_string(&id).unwrap_or_default(),
                );
                let _ = document::eval(&script).await;
            });
        },
    ));

    let on_hashtag: EventHandler<String> = EventHandler::new(move |tag: String| {
        navigator().push(crate::routes::Route::Hashtag { tag });
    });

    let progress_now = *progress.read();
    let widths: Vec<f64> = (0..group.stories.len())
        .map(|i| {
            if i < s {
                100.0
            } else if i == s {
                (progress_now * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            }
        })
        .collect();
    let time_text = format_relative_time_or(story.created_at, "now");

    let forward_for_tap = forward;
    let forward_for_edge = forward;
    let back_for_edge = back;
    let forward_for_ended = forward;

    rsx! {
        div {
            class: "fixed inset-0 z-50 bg-black text-white select-none",
            onclick: move |_| {
                // A long hold was a pause, not a tap.
                if *hold_ms.read() > HOLD_THRESHOLD_MS {
                    return;
                }
                forward_for_tap.call(());
            },
            onpointerdown: move |_| {
                paused.set(true);
                hold_ms.set(crate::platform::timestamp::now_millis());
            },
            onpointerup: move |_| {
                let started = *hold_ms.read();
                paused.set(false);
                hold_ms.set(
                    crate::platform::timestamp::now_millis().saturating_sub(started),
                );
            },
            onpointercancel: move |_| {
                paused.set(false);
                hold_ms.set(HOLD_THRESHOLD_MS + 1);
            },

            // Progress bars: one per story of this creator.
            div {
                class: "absolute top-0 left-0 right-0 z-20 px-3",
                style: "padding-top:calc(env(safe-area-inset-top, 0px) + 10px);",
                div { class: "flex gap-1",
                    for (i, w) in widths.iter().enumerate() {
                        div {
                            key: "{i}",
                            class: "flex-1 h-[3px] rounded-full bg-white/25 overflow-hidden",
                            div {
                                class: "h-full bg-white",
                                style: "width:{w}%;",
                            }
                        }
                    }
                }
            }

            // Header: author, time, close.
            div {
                class: "absolute left-0 right-0 z-20 flex items-center gap-2 px-3",
                style: "top:calc(env(safe-area-inset-top, 0px) + 26px);",
                StoryAvatar { pubkey: "{group.author}", size: 32 }
                span { class: "font-semibold text-sm drop-shadow",
                    StoryAuthorName { pubkey: "{group.author}" }
                }
                span { class: "text-white/60 text-xs", "{time_text}" }
                div { class: "flex-1" }
                button {
                    class: "p-2 hover:bg-white/10 rounded-full",
                    aria_label: "Close",
                    onclick: move |_| on_close.call(()),
                    svg {
                        class: "w-6 h-6",
                        view_box: "0 0 24 24",
                        fill: "none",
                        stroke: "currentColor",
                        stroke_width: "2",
                        stroke_linecap: "round",
                        path { d: "M6 6l12 12M18 6L6 18" }
                    }
                }
            }

            // Media with its text stickers, in the exact media rectangle.
            div { class: "absolute inset-0 flex items-center justify-center overflow-hidden",
                StoryStageFrame { aspect: story.media.aspect(),
                    if is_video {
                        video {
                            id: "{video_element_id}",
                            class: "w-full h-full object-contain",
                            src: "{story.media.url}",
                            autoplay: true,
                            "playsinline": "true",
                            poster: story.media.preview.clone().unwrap_or_default(),
                            onended: move |_| forward_for_ended.call(()),
                            ontimeupdate: {
                                let video_element_id = video_element_id.clone();
                                let mut progress = progress;
                                move |_| {
                                    let id = video_element_id.clone();
                                    spawn(async move {
                                        let script = format!(
                                            "const v=document.getElementById({id});\
                                             if(v&&v.duration>0){{return v.currentTime/v.duration;}}\
                                             return 0;",
                                            id = serde_json::to_string(&id).unwrap_or_default(),
                                        );
                                        if let Ok(value) = document::eval(&script).await {
                                            if let Some(ratio) = value.as_f64() {
                                                progress.set(ratio.clamp(0.0, 1.0));
                                            }
                                        }
                                    });
                                }
                            },
                        }
                    } else {
                        img {
                            class: "w-full h-full object-contain",
                            src: "{story.media.url}",
                            alt: "Story",
                        }
                    }
                    for (i, overlay) in story.overlays.iter().enumerate() {
                        StoryTextSticker {
                            key: "{i}",
                            text: overlay.clone(),
                            on_hashtag: Some(on_hashtag),
                        }
                    }
                }
            }

            // Edge taps: back on the left, forward on the right. The middle
            // stays free for hashtag taps.
            div {
                class: "absolute left-0 top-0 bottom-0 w-1/4 z-10 cursor-pointer",
                onclick: move |evt| {
                    evt.stop_propagation();
                    back_for_edge.call(());
                },
            }
            div {
                class: "absolute right-0 top-0 bottom-0 w-1/4 z-10 cursor-pointer",
                onclick: move |evt| {
                    evt.stop_propagation();
                    forward_for_edge.call(());
                },
            }

            // Caption, when the story has one.
            if !story.caption.is_empty() {
                div {
                    class: "absolute left-0 right-0 bottom-0 z-20 px-4 pt-10 pb-4 \
                            bg-gradient-to-t from-black/60 to-transparent \
                            text-center text-sm leading-snug",
                    style: "padding-bottom:calc(env(safe-area-inset-bottom, 0px) + 16px);",
                    Caption { caption: story.caption.clone(), on_hashtag }
                }
            }
        }
    }
}

/// A caption whose `#hashtags` are tappable links.
#[component]
fn Caption(caption: String, on_hashtag: EventHandler<String>) -> Element {
    let segments = crate::components::stories::text_overlay::split_hashtags(&caption);
    rsx! {
        p { class: "drop-shadow break-words",
            for (i, (chunk, is_tag)) in segments.iter().enumerate() {
                if *is_tag {
                    span {
                        key: "{i}",
                        class: "font-bold underline cursor-pointer",
                        onclick: {
                            let tag = chunk.trim_start_matches('#').to_string();
                            move |_| on_hashtag.call(tag.clone())
                        },
                        "{chunk}"
                    }
                } else {
                    span { key: "{i}", "{chunk}" }
                }
            }
        }
    }
}
