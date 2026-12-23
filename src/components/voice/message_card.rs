use super::reply_composer::VoiceReplyComposer;
use super::waveform::{parse_imeta_waveform, VoiceWaveform};
use crate::components::icons::{
    BookmarkIcon, MessageCircleIcon, PauseBarsIcon, PlaySolidIcon, Repeat2Icon, ShareIcon, ZapIcon,
};
use crate::components::{
    NoteFollowReportBanner, NoteMenu, ReactionButton, SensitiveGuard, UserAvatar, WotAuthorCue,
    ZapModal,
};
use crate::hooks::{
    get_global_interaction, use_author_metadata, use_reaction, UseGlobalInteraction,
};
use crate::platform::clipboard::copy_to_clipboard;
use crate::routes::Route;
use crate::services::aggregation::InteractionCounts;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::{bookmarks, nostr_client, voice_messages_store};
use crate::utils::nip36;
use crate::utils::truncate_pubkey;
use dioxus::events::{MediaData, MouseData};
use dioxus::prelude::*;
#[cfg(feature = "web")]
use dioxus::web::WebEventExt;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::nips::nip19::Nip19Event;
use nostr_sdk::prelude::{Event as NostrEvent, Kind, ToBech32};
use std::sync::Arc;
#[cfg(feature = "web")]
use wasm_bindgen::JsCast;

/// Extract parent event ID from a `kind 1244` NIP-22/NIP-A0 voice reply.
fn parent_reply_event_id(event: &NostrEvent) -> Option<String> {
    if event.kind != Kind::VoiceMessageReply {
        return None;
    }
    // NIP-22 uses lowercase `e` for immediate parent, uppercase `E` for root.
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(String::as_str) == Some("e")
            && let Some(id) = s.get(1)
            && !id.trim().is_empty()
        {
            return Some(id.clone());
        }
    }
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(String::as_str) == Some("E")
            && let Some(id) = s.get(1)
            && !id.trim().is_empty()
        {
            return Some(id.clone());
        }
    }
    None
}

#[component]
pub fn VoiceMessageCard(
    event: NostrEvent,
    #[props(default = None)] precomputed_counts: Option<InteractionCounts>,
    #[props(default = false)] show_wot_cue: bool,
    #[props(default = false)] show_report_banner: bool,
) -> Element {
    let toast = consume_toast();
    let author_pubkey = event.pubkey.to_string();
    let visibility = crate::stores::social::content_policy::use_event_visibility(event.clone());
    let raw_audio_url = event.content.trim().to_string();
    let safe_audio_url = nostrblue_protocol::validation::is_public_media_url(&raw_audio_url)
        .then_some(raw_audio_url);
    let created_at = event.created_at;
    let event_id = event.id;
    let event_id_str = event_id.to_string();
    let event_clone = event.clone();
    let event_arc = Arc::new(event.clone());
    let author_metadata = use_author_metadata(author_pubkey.clone());
    let waveform_samples = use_memo({
        let ev = event.clone();
        move || parse_imeta_waveform(&ev)
    });
    let parent_id = parent_reply_event_id(&event);

    #[allow(unused_mut)]
    let mut duration = use_signal(|| 0.0f64);
    let mut current_time = use_signal(|| 0.0f64);
    let mut show_reply_modal = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut is_reposting = use_signal(|| false);
    let mut is_bookmarking = use_signal(|| false);
    let is_bookmarked = bookmarks::is_bookmarked(&event_id_str);
    let has_signer = *HAS_SIGNER.read();
    let reaction = use_reaction(
        event_id_str.clone(),
        author_pubkey.clone(),
        precomputed_counts.as_ref(),
    );
    let mut reply_count = use_signal(|| 0usize);
    let mut repost_count = use_signal(|| 0usize);
    let mut zap_amount_sats = use_signal(|| 0u64);
    let mut is_reposted = use_signal(|| false);
    let mut is_zapped = use_signal(|| false);
    let audio_id = format!("voice-audio-{}", event_id_str);
    let imeta_duration = crate::utils::event::imeta_duration(&event);

    use_effect(use_reactive(&precomputed_counts, move |counts_opt| {
        if let Some(counts) = counts_opt {
            reply_count.set(counts.replies);
            repost_count.set(counts.reposts);
            zap_amount_sats.set(counts.zap_amount_sats);
            is_reposted.set(counts.user_reposted.unwrap_or(false));
            is_zapped.set(counts.user_zapped.unwrap_or(false));
        }
    }));
    let has_precomputed = precomputed_counts.is_some();
    let event_id_for_global = event_id_str.clone();
    use_effect(use_reactive(
        &(event_id_str.clone(), has_precomputed),
        move |(eid, has_pre)| {
            if has_pre {
                return;
            }
            if let Some(counts) = get_global_interaction(&eid) {
                reply_count.set(counts.replies);
                repost_count.set(counts.reposts);
                zap_amount_sats.set(counts.zap_amount_sats);
                if let Some(v) = counts.user_reposted {
                    is_reposted.set(v);
                }
                if let Some(v) = counts.user_zapped {
                    is_zapped.set(v);
                }
            }
        },
    ));

    let toggle_play = move |e: MouseEvent| {
        e.stop_propagation();
        voice_messages_store::toggle_voice_message(event_id);
    };

    // Sync play/pause AND playbackRate whenever global voice state changes.
    let audio_id_for_effect = audio_id.clone();
    use_effect(move || {
        let playback = voice_messages_store::VOICE_PLAYBACK.read();
        let is_playing = playback.currently_playing == Some(event_id);
        let rate = playback.playback_rate;
        drop(playback);
        let audio_id_clone = audio_id_for_effect.clone();
        spawn(async move {
            let id = serde_json::to_string(&audio_id_clone).unwrap_or_default();
            let play_lit = if is_playing { "true" } else { "false" };
            let rate_json = serde_json::to_string(&rate).unwrap_or_else(|_| "1.0".to_string());
            let js = format!(
                "(function(){{var a=document.getElementById({id});if(!a)return;a.playbackRate={rate_json};if({play_lit}){{a.play().catch(function(){{}});}}else{{a.pause();}}}})();"
            );
            let _ = document::eval(&js).await;
        });
    });

    #[cfg(feature = "web")]
    let handle_timeupdate = move |evt: Event<MediaData>| {
        if let Some(target) = evt.data.as_web_event().target()
            && let Some(audio) = target.dyn_ref::<web_sys::HtmlAudioElement>()
        {
            let time = audio.current_time();
            if !time.is_nan() {
                current_time.set(time);
                if voice_messages_store::is_playing(&event_id) {
                    voice_messages_store::set_current_time(time);
                }
            }
        }
    };
    #[cfg(not(feature = "web"))]
    let handle_timeupdate = move |_: Event<MediaData>| {};

    #[cfg(feature = "web")]
    let handle_loadedmetadata = move |evt: Event<MediaData>| {
        if let Some(target) = evt.data.as_web_event().target()
            && let Some(audio) = target.dyn_ref::<web_sys::HtmlAudioElement>()
        {
            let dur = audio.duration();
            if dur.is_finite() && dur > 0.0 {
                duration.set(dur);
                if voice_messages_store::is_playing(&event_id) {
                    voice_messages_store::set_duration(dur);
                }
            }
        }
    };
    #[cfg(not(feature = "web"))]
    let handle_loadedmetadata = move |_: Event<MediaData>| {};

    let handle_ended = move |_: Event<MediaData>| {
        voice_messages_store::pause_voice_message();
        current_time.set(0.0);
    };

    #[cfg(not(feature = "web"))]
    {
        let audio_id_poll = audio_id.clone();
        use_future(move || {
            let audio_id_poll = audio_id_poll.clone();
            async move {
                loop {
                    crate::platform::timer::sleep_ms(180).await;
                    if voice_messages_store::VOICE_PLAYBACK.read().currently_playing
                        != Some(event_id)
                    {
                        continue;
                    }
                    let id = serde_json::to_string(&audio_id_poll).unwrap_or_default();
                    let js = format!(
                        "(function(){{var a=document.getElementById({id});if(!a)return null;return [a.currentTime||0,a.duration||0,a.ended];}})();"
                    );
                    if let Ok(v) = document::eval(&js).await
                        && let Some(arr) = v.as_array()
                    {
                        let t = arr.first().and_then(|x| x.as_f64()).unwrap_or(0.0);
                        let d = arr.get(1).and_then(|x| x.as_f64()).unwrap_or(0.0);
                        let ended = arr.get(2).and_then(|x| x.as_bool()).unwrap_or(false);
                        if !t.is_nan() {
                            current_time.set(t);
                            voice_messages_store::set_current_time(t);
                        }
                        if d.is_finite() && d > 0.0 {
                            duration.set(d);
                            voice_messages_store::set_duration(d);
                        }
                        if ended {
                            voice_messages_store::pause_voice_message();
                            current_time.set(0.0);
                        }
                    }
                }
            }
        });
    }

    let audio_id_seek = audio_id.clone();
    let imeta_dur_seek = imeta_duration;
    let handle_waveform_seek = use_callback(move |frac: f64| {
        let dur_est = imeta_dur_seek.unwrap_or(*duration.peek());
        let frac_clamped = frac.clamp(0.0, 1.0);
        if dur_est > 0.0 {
            current_time.set(frac_clamped * dur_est);
        }
        // If not yet playing, start playback from the scrubbed position.
        if voice_messages_store::VOICE_PLAYBACK.peek().currently_playing != Some(event_id) {
            voice_messages_store::toggle_voice_message(event_id);
        }
        let aid = audio_id_seek.clone();
        spawn(async move {
            let id = serde_json::to_string(&aid).unwrap_or_default();
            let frac_json =
                serde_json::to_string(&frac_clamped).unwrap_or_else(|_| "0.0".to_string());
            let js = format!(
                "(function(){{var a=document.getElementById({id});if(!a)return;var seek=function(){{if(isFinite(a.duration)&&a.duration>0){{a.currentTime={frac_json}*a.duration;}}}};if(a.readyState>=1){{seek();}}else{{a.addEventListener('loadedmetadata',seek,{{once:true}});a.load();}}}})();"
            );
            let _ = document::eval(&js).await;
        });
    });

    let event_id_for_repost = event_id_str.clone();
    let handle_repost = move |e: MouseEvent| {
        e.stop_propagation();
        let event_id_copy = event_id_for_repost.clone();
        is_reposting.set(true);
        spawn(async move {
            match nostr_client::publish_repost(event_id_copy, None).await {
                Ok(_) => {
                    is_reposted.set(true);
                    let cur = *repost_count.peek();
                    repost_count.set(cur + 1);
                }
                Err(e) => log::error!("Failed to publish repost: {}", e),
            }
            is_reposting.set(false);
        });
    };

    let is_active = voice_messages_store::is_playing(&event_id);
    let playback_rate = voice_messages_store::VOICE_PLAYBACK.read().playback_rate;
    let current_time_val = *current_time.read();
    let duration_val = imeta_duration.unwrap_or(*duration.read());
    let current_time_str = voice_messages_store::format_time(current_time_val);
    let duration_str = voice_messages_store::format_time(duration_val);
    let progress_frac = if duration_val > 0.0 {
        (current_time_val / duration_val).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let author_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
    let author_username = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.name.clone())
        .unwrap_or_default();
    let author_avatar = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .unwrap_or_default();

    let time_ago = {
        let diff = crate::platform::timestamp::now_secs().saturating_sub(created_at.as_secs());
        match crate::utils::time::span_unit(diff) {
            crate::utils::time::SpanUnit::Now => format!("{}s", diff),
            unit @ (crate::utils::time::SpanUnit::Minutes(_)
            | crate::utils::time::SpanUnit::Hours(_)) => {
                format!("{}{}", unit.count().unwrap_or(0), unit.suffix())
            }
            _ => format!("{}d", diff / 86400),
        }
    };

    let nav = use_navigator();
    let handle_click = {
        let voice_id = event_id_str.clone();
        let author_pk = author_pubkey.clone();
        move |_evt: Event<MouseData>| {
            #[cfg(feature = "web")]
            {
                if crate::platform::dom::target_matches(
                    _evt.data.as_web_event().as_ref(),
                    crate::platform::dom::CONTROL_IN_CARD_SELECTOR,
                ) {
                    return;
                }
            }
            nav.push(Route::AddressViewer {
                address: crate::utils::nips::nip19_urls::note_route_id(&voice_id, Some(&author_pk)),
            });
        }
    };

    let content_warning = nip36::get_content_warning(&event.tags);
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }

    let audio_player = rsx! {
        div { class: "mb-3",
            if let Some(ref valid_audio_url) = safe_audio_url {
                audio {
                    id: "{audio_id}",
                    src: "{valid_audio_url}",
                    preload: "none",
                    style: "display: none;",
                    ontimeupdate: handle_timeupdate,
                    onloadedmetadata: handle_loadedmetadata,
                    onended: handle_ended,
                }
            }
            div {
                class: if is_active {
                    "flex items-center gap-3 rounded-2xl bg-blue-500/8 border border-blue-500/35 px-3.5 py-3 transition"
                } else {
                    "flex items-center gap-3 rounded-2xl bg-muted/40 border border-border/60 px-3.5 py-3 transition"
                },
                button {
                    r#type: "button",
                    class: "shrink-0 w-10 h-10 rounded-full bg-gradient-to-br from-blue-500 to-blue-600 text-white hover:opacity-95 shadow-sm shadow-blue-500/25 transition flex items-center justify-center cursor-pointer",
                    aria_label: if is_active { "Pause voice message" } else { "Play voice message" },
                    onclick: toggle_play,
                    if is_active {
                        PauseBarsIcon { class: "w-4 h-4".to_string() }
                    } else {
                        PlaySolidIcon { class: "w-4 h-4 ml-0.5".to_string() }
                    }
                }
                div { class: "flex-1 min-w-0 space-y-1",
                    VoiceWaveform {
                        samples: waveform_samples(),
                        progress: progress_frac,
                        bar_count: 42,
                        active: is_active,
                        on_seek: Some(handle_waveform_seek),
                    }
                    div { class: "flex items-center justify-between text-[11px] text-muted-foreground tabular-nums",
                        span { "{current_time_str}" }
                        span { "{duration_str}" }
                    }
                }
                button {
                    r#type: "button",
                    class: "shrink-0 px-2 py-1 rounded-full bg-background/80 border border-border/70 text-[11px] font-semibold text-foreground hover:border-blue-500/50 transition tabular-nums cursor-pointer",
                    title: "Cycle playback speed (1× / 1.5× / 2×)",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        voice_messages_store::cycle_playback_rate();
                    },
                    "{voice_messages_store::format_playback_rate(playback_rate)}"
                }
            }
        }
    };

    let event_id_bookmark = event_id_str.clone();
    rsx! {
        if !has_precomputed {
            UseGlobalInteraction { event_id: event_id_for_global }
        }
        div {
            class: "p-4 hover:bg-accent/30 transition cursor-pointer border-b border-border/70",
            role: "button",
            tabindex: "0",
            "data-card-root": "true",
            onclick: handle_click,
            onkeydown: {
                let voice_id = event_id_str.clone();
                let author_pk = author_pubkey.clone();
                move |evt: KeyboardEvent| {
                    let activate = match evt.key() {
                        Key::Enter => true,
                        Key::Character(c) => c == " ",
                        _ => false,
                    };
                    if !activate {
                        return;
                    }
                    #[cfg(feature = "web")]
                    {
                        if crate::platform::dom::target_matches(
                            evt.data.as_web_event().as_ref(),
                            crate::platform::dom::CONTROL_IN_CARD_SELECTOR,
                        ) {
                            return;
                        }
                    }
                    evt.prevent_default();
                    nav.push(Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::note_route_id(&voice_id, Some(&author_pk)),
                    });
                }
            },
            if show_report_banner {
                NoteFollowReportBanner { event_id: event_id_str.clone() }
            }
            if let Some(ref pid) = parent_id {
                div { class: "mb-2",
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::note_route_id(pid, None),
                        },
                        onclick: |e: MouseEvent| e.stop_propagation(),
                        class: "inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full bg-muted/70 hover:bg-accent text-[11px] font-medium text-muted-foreground hover:text-foreground transition",
                        MessageCircleIcon { class: "w-3 h-3 text-blue-500".to_string() }
                        "Voice reply · View thread"
                    }
                }
            }
            div { class: "flex items-start gap-3 mb-3",
                Link {
                    to: Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey),
                    },
                    class: "shrink-0",
                    onclick: |e: MouseEvent| e.stop_propagation(),
                    UserAvatar {
                        picture: Some(author_avatar),
                        name: author_name.clone(),
                        class: "w-10 h-10 rounded-full".to_string(),
                        disc_class: "bg-gradient-to-br from-blue-500 to-blue-600 text-white font-bold text-sm".to_string(),
                    }
                }
                div { class: "flex-1 min-w-0",
                    div { class: "flex items-start justify-between gap-2",
                        div { class: "flex items-center gap-1.5 flex-wrap min-w-0",
                            Link {
                                to: Route::AddressViewer {
                                    address: crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey),
                                },
                                class: "hover:underline flex items-center gap-1.5 min-w-0",
                                onclick: |e: MouseEvent| e.stop_propagation(),
                                span { class: "font-semibold text-sm text-foreground truncate", "{author_name}" }
                                if !author_username.is_empty() && author_username != author_name {
                                    span { class: "text-muted-foreground text-xs truncate",
                                        "@{author_username}"
                                    }
                                }
                            }
                            if show_wot_cue {
                                WotAuthorCue { author_pubkey: author_pubkey.clone() }
                            }
                            span { class: "text-muted-foreground text-xs shrink-0", "· {time_ago}" }
                            crate::components::attestations::AttestationSummaryPill {
                                assertion_ref: nostrblue_protocol::attestations::assertion_ref_for_event(&event),
                                assertion_kind: event.kind.as_u16(),
                                fetch_on_mount: false,
                                compact: true,
                            }
                        }
                        div {
                            onclick: |e: MouseEvent| e.stop_propagation(),
                            NoteMenu {
                                author_pubkey: author_pubkey.clone(),
                                event_id: event_id_str.clone(),
                                event: event_arc.clone(),
                            }
                        }
                    }
                }
            }
            SensitiveGuard {
                reason: content_warning,
                {audio_player}
            }
            div { class: "flex items-center justify-between max-w-md -ml-2 text-muted-foreground",
                button {
                    r#type: "button",
                    aria_label: "Voice reply",
                    class: if *show_reply_modal.read() {
                        "flex items-center gap-1 text-blue-500 px-2 py-1.5 rounded transition cursor-pointer"
                    } else {
                        "flex items-center gap-1 hover:text-blue-500 hover:bg-blue-500/10 px-2 py-1.5 rounded transition cursor-pointer"
                    },
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        show_reply_modal.set(true);
                    },
                    MessageCircleIcon { class: "w-4 h-4".to_string() }
                    if *reply_count.read() > 0 {
                        span { class: "text-xs", "{reply_count.read()}" }
                    }
                }
                button {
                    r#type: "button",
                    aria_label: "Repost",
                    class: if *is_reposted.read() {
                        "flex items-center gap-1 text-green-500 px-2 py-1.5 rounded transition cursor-pointer"
                    } else {
                        "flex items-center gap-1 hover:text-green-500 hover:bg-green-500/10 px-2 py-1.5 rounded transition cursor-pointer"
                    },
                    onclick: handle_repost,
                    disabled: *is_reposting.read() || *is_reposted.read() || !has_signer,
                    Repeat2Icon { class: "w-4 h-4".to_string() }
                    if *repost_count.read() > 0 {
                        span { class: "text-xs", "{repost_count.read()}" }
                    }
                }
                ReactionButton {
                    reaction: reaction.clone(),
                    has_signer,
                    icon_class: "w-4 h-4".to_string(),
                    count_class: "text-xs".to_string(),
                }
                button {
                    r#type: "button",
                    aria_label: "Zap",
                    class: if *is_zapped.read() {
                        "flex items-center gap-1 text-amber-500 px-2 py-1.5 rounded transition cursor-pointer"
                    } else {
                        "flex items-center gap-1 hover:text-amber-500 hover:bg-amber-500/10 px-2 py-1.5 rounded transition cursor-pointer"
                    },
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        show_zap_modal.set(true);
                    },
                    ZapIcon { class: "w-4 h-4".to_string(), filled: *is_zapped.read() }
                    if *zap_amount_sats.read() > 0 {
                        span { class: "text-xs", "{zap_amount_sats.read()}" }
                    }
                }
                button {
                    r#type: "button",
                    aria_label: "Bookmark",
                    class: if is_bookmarked {
                        "flex items-center text-blue-500 hover:bg-blue-500/10 px-2 py-1.5 rounded transition cursor-pointer"
                    } else {
                        "flex items-center hover:text-blue-500 hover:bg-blue-500/10 px-2 py-1.5 rounded transition cursor-pointer"
                    },
                    disabled: !has_signer || *is_bookmarking.read(),
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        if !has_signer || *is_bookmarking.read() {
                            return;
                        }
                        let eid = event_id_bookmark.clone();
                        let cur = bookmarks::is_bookmarked(&eid);
                        is_bookmarking.set(true);
                        spawn(async move {
                            let res = if cur {
                                bookmarks::unbookmark_event(eid).await
                            } else {
                                bookmarks::bookmark_event(eid).await
                            };
                            if let Err(err) = res {
                                log::error!("Failed to toggle voice bookmark: {err}");
                            }
                            is_bookmarking.set(false);
                        });
                    },
                    BookmarkIcon { class: "w-4 h-4".to_string(), filled: is_bookmarked }
                }
                button {
                    r#type: "button",
                    aria_label: "Share",
                    class: "flex items-center hover:text-blue-500 hover:bg-blue-500/10 px-2 py-1.5 rounded transition cursor-pointer",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        let nevent = Nip19Event::new(event_id).author(event.pubkey);
                        if let Ok(nevent_str) = nevent.to_bech32() {
                            let share_url = format!("https://njump.me/{nevent_str}");
                            let toast_api = toast;
                            spawn(async move {
                                if copy_to_clipboard(&share_url).await.is_ok() {
                                    toast_api.success("Link copied".to_string(), ToastOptions::new());
                                } else {
                                    toast_api.error("Copy failed".to_string(), ToastOptions::new());
                                }
                            });
                        }
                    },
                    ShareIcon { class: "w-4 h-4".to_string(), filled: false }
                }
            }
            if *show_reply_modal.read() {
                VoiceReplyComposer {
                    reply_to: event_clone.clone(),
                    on_close: move |_| show_reply_modal.set(false),
                    on_success: move |_| {
                        let cur = *reply_count.peek();
                        reply_count.set(cur + 1);
                        show_reply_modal.set(false);
                    },
                }
            }
            if *show_zap_modal.read() {
                ZapModal {
                    recipient_pubkey: author_pubkey.clone(),
                    recipient_name: author_name.clone(),
                    lud16: author_metadata.read().as_ref().and_then(|m| m.lud16.clone()),
                    lud06: author_metadata.read().as_ref().and_then(|m| m.lud06.clone()),
                    event_id: Some(event_id_str.clone()),
                    zap_splits: nostrblue_protocol::zap_splits::parse_zap_splits(event.tags.as_slice()),
                    zapraiser_target_sats: nostrblue_protocol::zap_splits::parse_zapraiser_sats(event.tags.as_slice()),
                    on_close: move |_| show_zap_modal.set(false),
                }
            }
        }
    }
}

#[component]
pub fn VoiceMessageCardSkeleton() -> Element {
    rsx! {
        div { class: "p-4 space-y-3 border-b border-border/70 animate-pulse",
            div { class: "flex items-center gap-3",
                div { class: "w-10 h-10 rounded-full bg-muted shrink-0" }
                div { class: "space-y-1.5 flex-1",
                    div { class: "h-3.5 bg-muted rounded w-32" }
                    div { class: "h-3 bg-muted rounded w-20" }
                }
            }
            div { class: "h-16 rounded-2xl bg-muted/70 w-full" }
            div { class: "flex items-center gap-6",
                div { class: "h-3.5 w-8 bg-muted rounded" }
                div { class: "h-3.5 w-8 bg-muted rounded" }
                div { class: "h-3.5 w-8 bg-muted rounded" }
                div { class: "h-3.5 w-8 bg-muted rounded" }
            }
        }
    }
}
