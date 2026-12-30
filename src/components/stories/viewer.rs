//! Full-screen Stories 2.0 viewer:
//! - Progress bars, edge taps, press-and-hold pause, keyboard nav
//!   (`ArrowLeft`/`ArrowRight`/`Space`/`M`/`Escape`), touch swipe gestures
//!   (swipe down to dismiss, swipe left/right between creators)
//! - Clickable author header, Close Friends emerald badge, encrypted photo/video playback
//! - Lightweight video progress poller (replaces 4x/sec `ontimeupdate` JS eval)
//! - Next-story image preloading, mute/unmute toggle
//! - Own stories: opt-in `StoryViewersSheet` + NIP-09 delete
//! - Other stories: quick emoji reactions, NIP-17 DM reply, and Zap modal (public only)

use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::event::{EventBuilder, EventId, Kind, Tag};
use nostr::key::PublicKey;
use nostr::nips::nip19::{Nip19Event, ToBech32};
use nostrblue_protocol::stories::{KIND_PICTURE, KIND_SHORT_VIDEO};

use crate::components::icons::{
    AlertTriangleIcon, CloseIcon, EyeIcon, FlagIcon, LockIcon, PauseIcon, PlayIcon, SendIcon,
    StarFilledIcon, TrashIcon, VolumeIcon, VolumeXIcon, ZapIcon,
};
use crate::components::sensitive_content::SensitiveContent;
use crate::components::stories::avatar::{StoryAuthorName, StoryAvatar};
use crate::components::stories::media_measure::measure_media;
use crate::components::stories::text_overlay::{StoryStageFrame, StoryTextSticker};
use crate::components::stories::viewers_sheet::StoryViewersSheet;
use crate::components::{EncryptedMediaImage, EncryptedMediaVideo, ReportModal, ZapModal};
use crate::hooks::use_author_metadata;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::close_friends_store::delivery::send_private_reaction;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::stories_store::{self, receipts, seen, StoryGroup, STORIES_TICK};
use crate::stores::ui::settings_store;
use crate::stores::{auth_store, dms, publish_queue};
use crate::utils::format::format_relative_time_or;
use crate::utils::truncate_pubkey;

const PHOTO_DURATION_MS: f64 = 5000.0;
const TICK_MS: u32 = 50;
const VIDEO_POLL_MS: u32 = 140;
/// A press longer than this is a pause, not a tap.
const HOLD_THRESHOLD_MS: u64 = 250;
/// Quick emoji palette on the story bottom bar.
const QUICK_EMOJIS: [&str; 4] = ["❤️", "🔥", "😂", "👏"];

fn media_element_id(story_id: &str, is_video: bool) -> String {
    let prefix = if is_video { "story-video-" } else { "story-media-" };
    format!("{prefix}{}", &story_id[..story_id.len().min(16)])
}

#[component]
pub fn StoryViewer(
    groups: Vec<StoryGroup>,
    #[props(default = 0)] start_group: usize,
    #[props(default)] start_story: Option<usize>,
    on_close: EventHandler<()>,
) -> Element {
    if groups.is_empty() {
        return rsx! {};
    }
    rsx! {
        StoryViewerInner {
            groups,
            start_group,
            start_story,
            on_close,
        }
    }
}

#[component]
fn StoryViewerInner(
    groups: Vec<StoryGroup>,
    start_group: usize,
    start_story: Option<usize>,
    on_close: EventHandler<()>,
) -> Element {
    let start_group = start_group.min(groups.len() - 1);
    let nav = navigator();
    let toast = consume_toast();

    let overlay = crate::components::overlay::use_overlay(50);
    crate::components::overlay::use_focus_return(overlay);
    use_effect(move || {
        if !*crate::stores::back_navigation::STORY_VIEWER_OPEN.read() {
            on_close.call(());
        }
    });
    use_drop(move || {
        if dioxus::core::Runtime::try_current().is_some() {
            let mut open_sig = crate::stores::back_navigation::STORY_VIEWER_OPEN.signal();
            if let Ok(mut open_flag) = open_sig.try_write() {
                *open_flag = false;
            }
        }
    });

    let mut group_idx = use_signal(|| start_group);
    let initial_story = match start_story {
        Some(idx) => groups
            .get(start_group)
            .map(|g| idx.min(g.stories.len().saturating_sub(1)))
            .unwrap_or(0),
        None => groups
            .get(start_group)
            .map(|g| g.first_unseen(&|id| seen::has_seen(id)))
            .unwrap_or(0),
    };
    let mut story_idx: Signal<usize> = use_signal(|| initial_story);
    let mut progress = use_signal(|| 0.0f64);
    let mut paused = use_signal(|| false);
    let mut muted = use_signal(|| false);
    let mut hold_ms = use_signal(|| 0u64);
    let mut swipe_start = use_signal(|| Option::<(f64, f64)>::None);
    let mut show_viewers = use_signal(|| false);
    let mut show_zap = use_signal(|| false);
    let mut show_report = use_signal(|| false);
    let mut reply_draft = use_signal(String::new);
    let mut reply_focused = use_signal(|| false);
    let mut sending_reply = use_signal(|| false);
    let mut deleting = use_signal(|| false);

    let generation = use_stale_guard();
    let mut run = use_signal(|| 0u64);
    let mut revealed = use_signal(|| {
        use crate::stores::ui::settings_store::AppSettingsStoreExt;
        *settings_store::SETTINGS
            .resolve()
            .show_sensitive_content()
            .read()
    });
    let mut measured_aspect = use_signal(|| None::<f64>);

    let _ = *STORIES_TICK.read();

    let mut groups_sig = use_signal(|| groups.clone());
    if *groups_sig.peek() != groups {
        groups_sig.set(groups.clone());
    }
    let groups_timer = groups.clone();
    let groups_reset = groups.clone();

    let forward: EventHandler<()> = use_callback(move |(): ()| {
        let groups_nav = groups_sig.peek();
        if groups_nav.is_empty() {
            return;
        }
        let g = (*group_idx.read()).min(groups_nav.len() - 1);
        let s = (*story_idx.read()).min(groups_nav[g].stories.len().saturating_sub(1));
        if s + 1 < groups_nav[g].stories.len() {
            story_idx.set(s + 1);
        } else if g + 1 < groups_nav.len() {
            receipts::flush(Some(&groups_nav[g].author));
            group_idx.set(g + 1);
            let next = groups_nav[g + 1].first_unseen(&|id| seen::has_seen(id));
            story_idx.set(next);
        } else {
            receipts::flush(None);
            on_close.call(());
        }
    });

    let back: EventHandler<()> = use_callback(move |(): ()| {
        let groups_back = groups_sig.peek();
        if groups_back.is_empty() {
            return;
        }
        let g = (*group_idx.read()).min(groups_back.len() - 1);
        let s = (*story_idx.read()).min(groups_back[g].stories.len().saturating_sub(1));
        if s > 0 {
            story_idx.set(s - 1);
        } else if g > 0 {
            receipts::flush(Some(&groups_back[g].author));
            group_idx.set(g - 1);
            let prev = groups_back[g - 1].first_unseen(&|id| seen::has_seen(id));
            story_idx.set(prev);
        } else {
            run.with_mut(|r| *r += 1);
        }
    });

    let next_creator: EventHandler<()> = use_callback(move |(): ()| {
        let groups_next_creator = groups_sig.peek();
        if groups_next_creator.is_empty() {
            return;
        }
        let g = (*group_idx.read()).min(groups_next_creator.len() - 1);
        if g + 1 < groups_next_creator.len() {
            receipts::flush(Some(&groups_next_creator[g].author));
            group_idx.set(g + 1);
            let next = groups_next_creator[g + 1].first_unseen(&|id| seen::has_seen(id));
            story_idx.set(next);
        } else {
            receipts::flush(None);
            on_close.call(());
        }
    });

    let prev_creator: EventHandler<()> = use_callback(move |(): ()| {
        let groups_prev_creator = groups_sig.peek();
        if groups_prev_creator.is_empty() {
            return;
        }
        let g = (*group_idx.read()).min(groups_prev_creator.len() - 1);
        if g > 0 {
            receipts::flush(Some(&groups_prev_creator[g].author));
            group_idx.set(g - 1);
            let prev = groups_prev_creator[g - 1].first_unseen(&|id| seen::has_seen(id));
            story_idx.set(prev);
        } else {
            run.with_mut(|r| *r += 1);
        }
    });

    let g_dep = *group_idx.read();
    let s_dep = *story_idx.read();
    let run_dep = *run.read();

    // Per-story reset
    use_effect(use_reactive(
        (&g_dep, &s_dep, &run_dep),
        move |(g, s, _run): (usize, usize, u64)| {
            let Some(story) = groups_reset.get(g).and_then(|grp| grp.stories.get(s)) else {
                return;
            };
            let show_all = {
                use crate::stores::ui::settings_store::AppSettingsStoreExt;
                *settings_store::SETTINGS
                    .resolve()
                    .show_sensitive_content()
                    .read()
            };
            revealed.set(story.content_warning.is_none() || show_all);
            measured_aspect.set(None);
            show_viewers.set(false);
            show_zap.set(false);
            show_report.set(false);
            if story.media.aspect().is_none() {
                let id = media_element_id(&story.id, story.media.is_video);
                spawn(async move {
                    if let Some((w, h)) = measure_media(&id).await {
                        measured_aspect.set(Some(f64::from(w) / f64::from(h)));
                    }
                });
            }
        },
    ));

    // Story playback lifecycle (photos 5s timer; videos lightweight 140ms progress poller)
    let forward_for_timer = forward;
    let revealed_dep = *revealed.read();
    use_effect(use_reactive(
        (&g_dep, &s_dep, &run_dep, &revealed_dep),
        move |(g, s, _run, _may_play): (usize, usize, u64, bool)| {
            let this_generation = generation.bump();
            progress.set(0.0);
            if !*revealed.read() {
                return;
            }
            let Some(story) = groups_timer.get(g).and_then(|grp| grp.stories.get(s)) else {
                return;
            };
            seen::mark_seen(&story.id);
            if let Some(me) = auth_store::get_pubkey()
                .and_then(|pk| PublicKey::parse(&pk).ok())
            {
                receipts::note_viewed(&story.author, &story.id, &me);
            }
            if !story.media.is_video {
                spawn(async move {
                    let mut elapsed = 0.0f64;
                    loop {
                        crate::platform::timer::sleep_ms(TICK_MS).await;
                        if generation.current() != this_generation {
                            break;
                        }
                        if *paused.peek()
                            || *show_viewers.peek()
                            || *show_zap.peek()
                            || *show_report.peek()
                            || *reply_focused.peek()
                        {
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
            } else {
                // Single lightweight progress poller instead of spawning eval on every ontimeupdate.
                let vid_id = media_element_id(&story.id, true);
                spawn(async move {
                    let id_json = serde_json::to_string(&vid_id).unwrap_or_default();
                    let script = format!(
                        "const v=document.getElementById({id_json});\
                         if(v&&v.duration>0){{return v.currentTime/v.duration;}}\
                         return null;"
                    );
                    loop {
                        crate::platform::timer::sleep_ms(VIDEO_POLL_MS).await;
                        if generation.current() != this_generation {
                            break;
                        }
                        if *paused.peek()
                            || *show_viewers.peek()
                            || *show_zap.peek()
                            || *show_report.peek()
                            || *reply_focused.peek()
                        {
                            continue;
                        }
                        if let Ok(val) = document::eval(&script).await
                            && let Some(ratio) = val.as_f64()
                        {
                            progress.set(ratio.clamp(0.0, 1.0));
                        }
                    }
                });
            }
        },
    ));

    let g = (*group_idx.read()).min(groups.len() - 1);
    let group = &groups[g];
    let s = (*story_idx.read()).min(group.stories.len().saturating_sub(1));
    let story = &group.stories[s];

    // Next public photo preload URL
    let next_preload_url: Option<String> = group
        .stories
        .get(s + 1)
        .or_else(|| groups.get(g + 1).and_then(|ng| ng.stories.first()))
        .filter(|next_s| !next_s.media.is_video && !next_s.is_private)
        .map(|next_s| next_s.media.url.clone());

    let video_element_id = media_element_id(&story.id, true);
    let image_element_id = media_element_id(&story.id, false);
    let is_video = story.media.is_video;
    let is_sensitive = story.content_warning.is_some();
    let is_private = story.is_private;
    let may_play = *revealed.read();
    let frame_aspect = story.media.aspect().or(*measured_aspect.read());

    let effective_paused = *paused.read()
        || *show_viewers.read()
        || *show_zap.read()
        || *show_report.read()
        || *reply_focused.read();
    let is_muted = *muted.read();

    // Sync video play/pause and mute state cleanly
    let vid_id_ctrl = video_element_id.clone();
    use_effect(use_reactive!(|(effective_paused, is_muted, g_dep, s_dep, revealed_dep)| {
        let _ = (g_dep, s_dep, revealed_dep);
        if !is_video {
            return;
        }
        let id = vid_id_ctrl.clone();
        let should_pause = effective_paused || !*revealed.peek();
        let muted_flag = is_muted;
        spawn(async move {
            let id_json = serde_json::to_string(&id).unwrap_or_default();
            let action = if should_pause { "pause" } else { "play" };
            let script = format!(
                "const v=document.getElementById({id_json});\
                 if(v){{v.muted={muted_flag};try{{v.{action}()}}catch(_){{}}}}"
            );
            let _ = document::eval(&script).await;
        });
    }));

    let on_hashtag: EventHandler<String> = use_callback(move |tag: String| {
        receipts::flush(None);
        on_close.call(());
        navigator().push(Route::Hashtag { tag });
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

    let me_hex = auth_store::get_pubkey();
    let has_signer = *HAS_SIGNER.read();
    let is_own_story = me_hex
        .as_deref()
        .is_some_and(|me| me.eq_ignore_ascii_case(&story.author));
    let viewer_count = if is_own_story {
        receipts::viewers_for_story(&story.id).len()
    } else {
        0
    };

    let author_meta = use_author_metadata(story.author.clone());
    let author_name = author_meta
        .read()
        .as_ref()
        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| truncate_pubkey(&story.author));
    let author_lud16 = author_meta.read().as_ref().and_then(|m| m.lud16.clone());
    let author_lud06 = author_meta.read().as_ref().and_then(|m| m.lud06.clone());
    let can_zap = !is_private && !is_own_story && (author_lud16.is_some() || author_lud06.is_some());

    let forward_for_tap = forward;
    let forward_for_edge = forward;
    let back_for_edge = back;
    let forward_for_ended = forward;
    let on_reveal: EventHandler<bool> = use_callback(move |value: bool| revealed.set(value));

    let media_element = rsx! {
        if let Some(enc) = story.media.encryption.clone() {
            if is_video {
                for enc in std::iter::once(enc) {
                    EncryptedMediaVideo {
                        key: "enc-vid-{story.id}",
                        url: story.media.url.clone(),
                        mime: story.media.mime.clone(),
                        encryption: enc,
                        sha256: story.media.sha256.clone(),
                        plain_sha256: story.media.plain_sha256.clone(),
                        preview_url: story.media.preview.clone(),
                        preview_encryption: story.media.preview_encryption.clone(),
                        preview_sha256: story.media.preview_sha256.clone(),
                        preview_plain_sha256: story.media.preview_plain_sha256.clone(),
                        blurhash: story.media.blurhash.clone(),
                        thumbhash: story.media.thumbhash.clone(),
                        muted: is_muted,
                        video_dom_id: video_element_id.clone(),
                        on_ended: move |_| forward_for_ended.call(()),
                    }
                }
            } else {
                for enc in std::iter::once(enc) {
                    EncryptedMediaImage {
                        key: "enc-img-{story.id}",
                        url: story.media.url.clone(),
                        mime: story.media.mime.clone(),
                        encryption: enc,
                        sha256: story.media.sha256.clone(),
                        plain_sha256: story.media.plain_sha256.clone(),
                        alt: "Close Friends story".to_string(),
                        dim: story.media.width.zip(story.media.height),
                        blurhash: story.media.blurhash.clone(),
                        thumbhash: story.media.thumbhash.clone(),
                        container_class: "w-full h-full".to_string(),
                        class: "w-full h-full object-contain".to_string(),
                        reserve_aspect: false,
                    }
                }
            }
        } else if is_video {
            for _ in std::iter::once(()) {
                video {
                    key: "pub-vid-{story.id}",
                    id: "{video_element_id}",
                    class: "w-full h-full object-contain",
                    src: "{story.media.url}",
                    autoplay: may_play,
                    muted: is_muted,
                    "playsinline": "true",
                    poster: story.media.preview.clone().unwrap_or_default(),
                    onended: move |_| forward_for_ended.call(()),
                }
            }
        } else {
            for _ in std::iter::once(()) {
                img {
                    key: "pub-img-{story.id}",
                    id: "{image_element_id}",
                    class: "w-full h-full object-contain",
                    src: "{story.media.url}",
                    alt: "Story",
                }
            }
        }
    };

    let story_id_cur = story.id.clone();
    let story_author_cur = story.author.clone();
    let story_recipients_cur = story.recipients.clone();
    let story_kind_num = if is_video { KIND_SHORT_VIDEO } else { KIND_PICTURE };

    // Send quick DM reply referencing the story
    let mut reply_target = use_signal(|| (story_id_cur.clone(), story_author_cur.clone(), is_private));
    let cur_reply_target = (story_id_cur.clone(), story_author_cur.clone(), is_private);
    if *reply_target.peek() != cur_reply_target {
        reply_target.set(cur_reply_target);
    }
    let send_story_reply = use_callback(move |_: ()| {
        let text = reply_draft.read().trim().to_string();
        if text.is_empty() || *sending_reply.peek() || !*HAS_SIGNER.peek() {
            return;
        }
        sending_reply.set(true);
        let (sid, author, priv_story) = reply_target.peek().clone();
        spawn(async move {
            let body = if !priv_story
                && let (Ok(eid), Ok(pk)) = (EventId::from_hex(&sid), PublicKey::parse(&author))
                && let Ok(nevent) = Nip19Event::new(eid).author(pk).to_bech32()
            {
                format!("{text}\n\nnostr:{nevent}")
            } else {
                format!("Replied to your story: {text}")
            };
            match dms::send_dm(author, body).await {
                Ok(_) => {
                    reply_draft.set(String::new());
                    reply_focused.set(false);
                    toast.success("Reply sent".to_string(), ToastOptions::new());
                }
                Err(e) => {
                    toast.error(format!("Failed to send reply: {e}"), ToastOptions::new());
                }
            }
            sending_reply.set(false);
        });
    });

    // Delete own story (NIP-09 for public, local removal for private)
    let story_id_del = story_id_cur.clone();
    let handle_delete_story = move |e: MouseEvent| {
        e.stop_propagation();
        if *deleting.peek() || !has_signer {
            return;
        }
        deleting.set(true);
        let sid = story_id_del.clone();
        let priv_story = is_private;
        spawn(async move {
            if !priv_story
                && let Ok(eid) = EventId::from_hex(&sid)
            {
                let builder = EventBuilder::new(Kind::EventDeletion, "Deleted story")
                    .tags([Tag::event(eid), Tag::custom("k", [story_kind_num.to_string()])]);
                if let Err(err) = publish_queue::enqueue_builder_tracked(
                    builder,
                    publish_queue::types::QueueEventType::Other("delete_story".to_string()),
                )
                .await
                {
                    toast.error(format!("Delete failed: {err}"), ToastOptions::new());
                    deleting.set(false);
                    return;
                }
            }
            stories_store::remove_story(&sid);
            toast.success("Story deleted".to_string(), ToastOptions::new());
            deleting.set(false);
            on_close.call(());
        });
    };

    let author_nav = story_author_cur.clone();

    rsx! {
        div {
            class: "fixed inset-0 bg-black text-white select-none touch-pan-y",
            style: "z-index: {overlay.z_index()}",
            role: "dialog",
            aria_modal: "true",
            aria_label: "Story viewer",
            tabindex: "-1",
            onmounted: move |evt| async move {
                let _ = evt.set_focus(true).await;
            },
            onkeydown: move |evt: KeyboardEvent| {
                if !overlay.is_top() || *reply_focused.peek() || *show_report.peek() {
                    if evt.key() == Key::Escape && *reply_focused.peek() {
                        reply_focused.set(false);
                    }
                    return;
                }
                match evt.key() {
                    Key::Escape => {
                        evt.stop_propagation();
                        receipts::flush(None);
                        on_close.call(());
                    }
                    Key::ArrowRight => {
                        evt.stop_propagation();
                        forward.call(());
                    }
                    Key::ArrowLeft => {
                        evt.stop_propagation();
                        back.call(());
                    }
                    Key::Character(ref c) if c == " " => {
                        evt.prevent_default();
                        paused.with_mut(|p| *p = !*p);
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("m") => {
                        muted.with_mut(|m| *m = !*m);
                    }
                    _ => {}
                }
            },
            onclick: move |_| {
                if *hold_ms.read() > HOLD_THRESHOLD_MS
                    || *show_viewers.peek()
                    || *show_zap.peek()
                    || *show_report.peek()
                    || *reply_focused.peek()
                {
                    return;
                }
                forward_for_tap.call(());
            },
            onpointerdown: move |evt: Event<PointerData>| {
                if *show_viewers.peek()
                    || *show_zap.peek()
                    || *show_report.peek()
                    || *reply_focused.peek()
                {
                    return;
                }
                let c = evt.data().client_coordinates();
                swipe_start.set(Some((c.x, c.y)));
                paused.set(true);
                hold_ms.set(crate::platform::timestamp::now_millis());
            },
            onpointerup: move |evt: Event<PointerData>| {
                let started = *hold_ms.read();
                let elapsed = crate::platform::timestamp::now_millis().saturating_sub(started);
                paused.set(false);
                hold_ms.set(elapsed);
                if let Some((sx, sy)) = swipe_start.write().take() {
                    let c = evt.data().client_coordinates();
                    let dx = c.x - sx;
                    let dy = c.y - sy;
                    if dy > 80.0 && dy.abs() > dx.abs() * 1.4 {
                        hold_ms.set(HOLD_THRESHOLD_MS + 1);
                        receipts::flush(None);
                        on_close.call(());
                    } else if dx < -65.0 && dx.abs() > dy.abs() * 1.4 {
                        hold_ms.set(HOLD_THRESHOLD_MS + 1);
                        next_creator.call(());
                    } else if dx > 65.0 && dx.abs() > dy.abs() * 1.4 {
                        hold_ms.set(HOLD_THRESHOLD_MS + 1);
                        prev_creator.call(());
                    }
                }
            },
            onpointercancel: move |_| {
                swipe_start.set(None);
                paused.set(false);
                hold_ms.set(HOLD_THRESHOLD_MS + 1);
            },
            crate::components::overlay::OverlayShown { overlay }

            // Hidden next-story preload image
            if let Some(preload) = next_preload_url {
                img {
                    src: "{preload}",
                    alt: "",
                    aria_hidden: "true",
                    class: "hidden",
                }
            }

            // Progress bars
            div {
                class: "absolute top-0 left-0 right-0 z-20 px-3 pointer-events-none",
                style: "padding-top:calc(env(safe-area-inset-top, 0px) + 10px);",
                div { class: "flex gap-1",
                    for (i, w) in widths.iter().enumerate() {
                        div {
                            key: "{i}",
                            class: "flex-1 h-[3px] rounded-full bg-white/25 overflow-hidden",
                            div {
                                class: if is_private {
                                    "h-full bg-emerald-400"
                                } else {
                                    "h-full bg-white"
                                },
                                style: "width:{w}%;",
                            }
                        }
                    }
                }
            }

            // Top Header (stop_propagation so nothing here advances the story!)
            div {
                class: "absolute left-0 right-0 z-30 flex items-center gap-2 px-3",
                style: "top:calc(env(safe-area-inset-top, 0px) + 24px);",
                onclick: move |e: MouseEvent| e.stop_propagation(),
                onpointerdown: move |e| e.stop_propagation(),
                onpointerup: move |e| e.stop_propagation(),

                button {
                    r#type: "button",
                    class: "flex items-center gap-2 min-w-0 hover:opacity-90 transition cursor-pointer",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        receipts::flush(None);
                        on_close.call(());
                        nav.push(Route::Profile {
                            pubkey: author_nav.clone(),
                        });
                    },
                    StoryAvatar { pubkey: "{group.author}", size: 32 }
                    div { class: "min-w-0 text-left",
                        div { class: "flex items-center gap-1.5",
                            span { class: "font-semibold text-sm drop-shadow truncate",
                                StoryAuthorName { pubkey: "{group.author}" }
                            }
                            span { class: "text-white/65 text-xs shrink-0", "{time_text}" }
                        }
                        if is_private {
                            span { class: "inline-flex items-center gap-1 text-[10px] font-semibold text-emerald-300",
                                StarFilledIcon { class: "w-2.5 h-2.5".to_string() }
                                "Close Friends"
                            }
                        }
                    }
                }

                div { class: "flex-1" }

                // Pause / Play button
                button {
                    r#type: "button",
                    class: "p-2 hover:bg-white/15 rounded-full transition cursor-pointer",
                    aria_label: if *paused.read() { "Resume story" } else { "Pause story" },
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        paused.with_mut(|p| *p = !*p);
                    },
                    if *paused.read() {
                        PlayIcon { class: "w-4 h-4".to_string() }
                    } else {
                        PauseIcon { class: "w-4 h-4".to_string() }
                    }
                }

                // Mute / Unmute button for videos
                if is_video {
                    button {
                        r#type: "button",
                        class: "p-2 hover:bg-white/15 rounded-full transition cursor-pointer",
                        aria_label: if is_muted { "Unmute video" } else { "Mute video" },
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            muted.with_mut(|m| *m = !*m);
                        },
                        if is_muted {
                            VolumeXIcon { class: "w-4 h-4".to_string() }
                        } else {
                            VolumeIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }

                // Delete own story OR report non-own public story
                if is_own_story && has_signer {
                    button {
                        r#type: "button",
                        disabled: *deleting.read(),
                        class: "p-2 hover:bg-white/15 text-white/80 hover:text-rose-400 rounded-full transition cursor-pointer",
                        aria_label: "Delete story",
                        title: "Delete story",
                        onclick: handle_delete_story,
                        TrashIcon { class: "w-4 h-4".to_string() }
                    }
                } else if !is_own_story && !story.is_private && has_signer {
                    button {
                        r#type: "button",
                        class: "p-2 hover:bg-white/15 text-white/80 hover:text-rose-400 rounded-full transition cursor-pointer",
                        aria_label: "Report story",
                        title: "Report story",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            show_report.set(true);
                        },
                        FlagIcon { class: "w-4 h-4".to_string() }
                    }
                }

                // Close button (FIXED: stops propagation!)
                button {
                    r#type: "button",
                    class: "p-2 hover:bg-white/15 rounded-full transition cursor-pointer",
                    aria_label: "Close",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        receipts::flush(None);
                        on_close.call(());
                    },
                    CloseIcon { class: "w-5 h-5".to_string() }
                }
            }

            // Follow-authored NIP-56 report warning on public stories
            if !story.is_private {
                {
                    let story_reports =
                        crate::stores::social::wot_store::follow_reports_for_event(&story.id);
                    if !story_reports.is_empty() {
                        let reason = story_reports[0].report_type.clone();
                        let rcount = story_reports.len();
                        rsx! {
                            div {
                                class: "absolute top-[74px] left-3 right-3 z-20 flex justify-center pointer-events-none",
                                div { class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-destructive/90 backdrop-blur-md text-destructive-foreground text-xs font-medium shadow-md",
                                    AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                    span {
                                        if rcount == 1 {
                                            "Reported by 1 account you follow ({reason})"
                                        } else {
                                            "Reported by {rcount} accounts you follow ({reason})"
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        rsx! {}
                    }
                }
            }

            // Edge taps
            div {
                class: "absolute left-0 top-0 bottom-0 w-1/4 z-10 cursor-pointer",
                onclick: move |evt: MouseEvent| {
                    evt.stop_propagation();
                    if *hold_ms.read() > HOLD_THRESHOLD_MS {
                        return;
                    }
                    back_for_edge.call(());
                },
            }
            div {
                class: "absolute right-0 top-0 bottom-0 w-1/4 z-10 cursor-pointer",
                onclick: move |evt: MouseEvent| {
                    evt.stop_propagation();
                    if *hold_ms.read() > HOLD_THRESHOLD_MS {
                        return;
                    }
                    forward_for_edge.call(());
                },
            }

            // Media stage + stickers
            div {
                class: "absolute inset-0 flex items-center justify-center overflow-hidden",
                style: "container-type: size;",
                StoryStageFrame { aspect: frame_aspect,
                    if is_sensitive {
                        SensitiveContent {
                            reason: story.content_warning.clone().flatten(),
                            revealed: Some(revealed),
                            on_change: Some(on_reveal),
                            {media_element}
                        }
                    } else {
                        {media_element}
                    }
                    for (i, overlay_text) in story.overlays.iter().enumerate() {
                        StoryTextSticker {
                            key: "{i}",
                            text: overlay_text.clone(),
                            on_hashtag: Some(on_hashtag),
                        }
                    }
                }
            }

            // Bottom area: caption + interactive footer bar (stops propagation!)
            div {
                class: "absolute left-0 right-0 bottom-0 z-30 px-4 pt-10 \
                        bg-gradient-to-t from-black/80 via-black/45 to-transparent space-y-3",
                style: "padding-bottom:calc(env(safe-area-inset-bottom, 0px) + 14px);",
                onclick: move |e: MouseEvent| e.stop_propagation(),
                onpointerdown: move |e| e.stop_propagation(),
                onpointerup: move |e| e.stop_propagation(),

                if !story.caption.is_empty() {
                    div { class: "text-center text-sm leading-snug max-w-lg mx-auto",
                        Caption { caption: story.caption.clone(), on_hashtag }
                    }
                }

                // Own story footer: Viewers pill
                if is_own_story {
                    div { class: "flex items-center justify-center gap-3",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-2 px-4 py-2 rounded-full bg-white/15 hover:bg-white/25 backdrop-blur-md text-xs font-semibold text-white transition cursor-pointer",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                show_viewers.set(true);
                            },
                            EyeIcon { class: "w-4 h-4".to_string() }
                            if viewer_count == 0 {
                                span { "Viewers" }
                            } else if viewer_count == 1 {
                                span { "1 viewer" }
                            } else {
                                span { "{viewer_count} viewers" }
                            }
                        }
                        if is_private {
                            span { class: "inline-flex items-center gap-1 px-3 py-2 rounded-full bg-emerald-500/20 text-emerald-300 text-xs font-medium",
                                LockIcon { class: "w-3.5 h-3.5".to_string() }
                                "Close Friends"
                            }
                        }
                    }
                } else if has_signer {
                    // Other creator's story footer: quick DM reply + quick emojis + Zap (public only)
                    div { class: "max-w-lg mx-auto flex items-center gap-2",
                        div { class: "flex-1 flex items-center gap-1.5 px-3.5 py-1.5 rounded-full bg-white/15 backdrop-blur-md border border-white/20 focus-within:border-white/50",
                            input {
                                r#type: "text",
                                value: "{reply_draft}",
                                placeholder: "Reply privately...",
                                disabled: *sending_reply.read(),
                                class: "flex-1 bg-transparent text-sm text-white placeholder:text-white/60 focus:outline-hidden min-w-0",
                                onfocus: move |_| reply_focused.set(true),
                                onblur: move |_| reply_focused.set(false),
                                oninput: move |e| reply_draft.set(e.value()),
                                onkeydown: move |e: KeyboardEvent| {
                                    e.stop_propagation();
                                    if e.key() == Key::Enter {
                                        e.prevent_default();
                                        send_story_reply.call(());
                                    }
                                },
                            }
                            if !reply_draft.read().trim().is_empty() {
                                button {
                                    r#type: "button",
                                    disabled: *sending_reply.read(),
                                    class: "p-1 rounded-full text-white hover:bg-white/20 transition cursor-pointer",
                                    aria_label: "Send reply",
                                    onclick: move |_| send_story_reply.call(()),
                                    SendIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                        }

                        // Quick reactions
                        div { class: "flex items-center gap-1",
                            for emoji in QUICK_EMOJIS {
                                {
                                    let sid = story_id_cur.clone();
                                    let auth = story_author_cur.clone();
                                    let recs = story_recipients_cur.clone();
                                    let em = emoji.to_string();
                                    rsx! {
                                        button {
                                            key: "{emoji}",
                                            r#type: "button",
                                            class: "w-8 h-8 rounded-full bg-white/12 hover:bg-white/25 hover:scale-110 transition flex items-center justify-center text-base cursor-pointer",
                                            aria_label: "React {emoji}",
                                            onclick: move |e: MouseEvent| {
                                                e.stop_propagation();
                                                let sid = sid.clone();
                                                let auth = auth.clone();
                                                let recs = recs.clone();
                                                let em = em.clone();
                                                spawn(async move {
                                                    let res = if is_private {
                                                        send_private_reaction(&sid, &auth, story_kind_num, &recs, &em).await
                                                    } else if let (Ok(eid), Ok(pk)) = (EventId::from_hex(&sid), PublicKey::parse(&auth)) {
                                                        let builder = EventBuilder::new(Kind::Reaction, em.clone())
                                                            .tags([
                                                                Tag::event(eid),
                                                                Tag::public_key(pk),
                                                                Tag::custom("k", [story_kind_num.to_string()]),
                                                            ]);
                                                        publish_queue::enqueue_builder_tracked(
                                                            builder,
                                                            publish_queue::types::QueueEventType::Reaction,
                                                        )
                                                        .await
                                                        .map(|_| ())
                                                        .map_err(|err| err.to_string())
                                                    } else {
                                                        Err("Invalid story reference".to_string())
                                                    };
                                                    match res {
                                                        Ok(()) => toast.success(format!("Sent {em}"), ToastOptions::new()),
                                                        Err(err) => toast.error(format!("Reaction failed: {err}"), ToastOptions::new()),
                                                    }
                                                });
                                            },
                                            "{emoji}"
                                        }
                                    }
                                }
                            }
                            if can_zap {
                                button {
                                    r#type: "button",
                                    class: "w-8 h-8 rounded-full bg-amber-500/25 hover:bg-amber-500/40 text-amber-300 flex items-center justify-center transition cursor-pointer",
                                    aria_label: "Zap story",
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        show_zap.set(true);
                                    },
                                    ZapIcon { class: "w-4 h-4".to_string(), filled: false }
                                }
                            }
                        }
                    }
                }
            }

            // Own-story incoming viewers sheet
            if is_own_story {
                StoryViewersSheet {
                    story_id: story_id_cur.clone(),
                    open: *show_viewers.read(),
                    on_close: move |_| show_viewers.set(false),
                }
            }

            // Public story Zap modal
            if *show_zap.read() && can_zap {
                ZapModal {
                    recipient_pubkey: story_author_cur.clone(),
                    recipient_name: author_name,
                    lud16: author_lud16,
                    lud06: author_lud06,
                    event_id: Some(story_id_cur.clone()),
                    zap_splits: Vec::new(),
                    zapraiser_target_sats: None,
                    on_close: move |_| show_zap.set(false),
                }
            }

            // Public story NIP-56 Report modal (with BUD-09 blob hash)
            if *show_report.read() && !story.is_private && !is_own_story {
                ReportModal {
                    event_id: story_id_cur.clone(),
                    author_pubkey: story_author_cur.clone(),
                    blob_hashes: story.media.sha256.clone().into_iter().collect(),
                    on_close: move |_| show_report.set(false),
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
                            move |evt: MouseEvent| {
                                evt.stop_propagation();
                                on_hashtag.call(tag.clone());
                            }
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
