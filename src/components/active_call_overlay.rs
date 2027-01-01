//! Persistent WebRTC NIP-AC active-call overlay and minimized floating call pill.
//!
//! Mounted lazily behind `MARMOT_LOADER` (`src/routes/marmot_split.rs`) whenever
//! `nostrblue_core::lifecycle::CALL_OVERLAY_ACTIVE` is `true`, keeping the call
//! UI completely out of `main.wasm` when idle.

#[cfg(not(feature = "mobile_platform"))]
use crate::components::icons::PanelsIcon;
#[cfg(feature = "mobile_platform")]
use crate::components::icons::VolumeIcon;
use crate::components::icons::{
    AlertTriangleIcon, CheckIcon, MaximizeIcon, MicrophoneIcon, MicrophoneOffIcon, MinimizeIcon,
    PhoneCallIcon, PhoneOffIcon, SettingsIcon, ShieldIcon, UsersIcon, VideoIcon, XIcon,
};
use crate::components::modal::{Modal, ModalSize};
use crate::components::{PopoverBackdrop, UserAvatar};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::profiles;
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use nostrblue_core::stores::call_store::{self, ActiveCallState, CallPeerState, CallPhase};
use nostrblue_platform::timestamp::now_secs;
use nostrblue_platform::webrtc::{self, MediaDeviceSummary};
use nostrblue_protocol::nips::nip_ac::CallType;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

const LOCAL_VIDEO_ELEMENT_ID: &str = "nb-call-local-video";

fn remote_media_element_id(pubkey: &str) -> String {
    format!("nb-call-remote-{pubkey}")
}

fn format_call_duration(secs: u64) -> String {
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem = secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{rem:02}")
    } else {
        format!("{mins:02}:{rem:02}")
    }
}

fn resolve_peer_identity(pubkey: &str) -> (String, Option<String>) {
    if let Some(profile) = profiles::get_cached_profile_tracked(pubkey) {
        return (profile.get_display_name(), profile.picture);
    }
    profiles::queue_profile_request(pubkey.to_string());
    (format_npub_short(pubkey), None)
}

fn call_title_and_primary(state: &ActiveCallState) -> (String, Option<(String, Option<String>)>) {
    if state.phase == CallPhase::IncomingCall
        && let Some(ref caller) = state.caller_pubkey
    {
        let (name, pic) = resolve_peer_identity(caller);
        let title = if state.is_group && state.peers.len() > 1 {
            format!("{name} + {} others", state.peers.len().saturating_sub(1))
        } else {
            name
        };
        return (title, Some((caller.clone(), pic)));
    }

    if state.peers.is_empty() {
        if let Some(ref caller) = state.caller_pubkey {
            let (name, pic) = resolve_peer_identity(caller);
            return (name, Some((caller.clone(), pic)));
        }
        return ("Call".to_string(), None);
    }

    if !state.is_group && state.peers.len() == 1 {
        let pk = &state.peers[0].pubkey;
        let (name, pic) = resolve_peer_identity(pk);
        return (name, Some((pk.clone(), pic)));
    }

    let names: Vec<String> = state
        .peers
        .iter()
        .take(2)
        .map(|p| resolve_peer_identity(&p.pubkey).0)
        .collect();
    let title = if state.peers.len() > 2 {
        format!("{} +{}", names.join(", "), state.peers.len() - 2)
    } else {
        names.join(", ")
    };
    let primary = state.peers.first().map(|p| {
        let (_, pic) = resolve_peer_identity(&p.pubkey);
        (p.pubkey.clone(), pic)
    });
    (title, primary)
}

fn quality_badge_style(quality: &str) -> (&'static str, &'static str, &'static str) {
    match quality.trim().to_ascii_lowercase().as_str() {
        "good" => (
            "bg-emerald-500",
            "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border-emerald-500/25",
            "Good",
        ),
        "fair" => (
            "bg-amber-500",
            "bg-amber-500/12 text-amber-700 dark:text-amber-300 border-amber-500/25",
            "Fair",
        ),
        "poor" => (
            "bg-destructive",
            "bg-destructive/12 text-destructive border-destructive/25",
            "Poor",
        ),
        _ => (
            "bg-muted-foreground",
            "bg-muted text-muted-foreground border-border",
            "Checking",
        ),
    }
}

#[cfg(feature = "mobile_platform")]
fn next_audio_route(current: &str) -> &'static str {
    match current {
        "speaker" => "earpiece",
        "earpiece" => "bluetooth",
        _ => "speaker",
    }
}

#[cfg(feature = "mobile_platform")]
fn audio_route_label(route: &str) -> &'static str {
    match route {
        "earpiece" => "Earpiece",
        "bluetooth" => "Bluetooth",
        _ => "Speaker",
    }
}

/// Leaf status/elapsed-duration label that owns its own 1-second timer while
/// `Connected` so periodic clock ticks never re-render `<video>` tiles.
#[component]
fn CallStatusText(
    phase: CallPhase,
    call_type: Option<CallType>,
    started_at_secs: Option<u64>,
    connected_at_secs: Option<u64>,
    end_reason: Option<String>,
    class: String,
) -> Element {
    let mut now_tick_secs = use_signal(now_secs);
    let ticker_guard = use_stale_guard();

    let is_connected = phase == CallPhase::Connected;
    use_effect(use_reactive(&is_connected, move |connected| {
        let stamp = ticker_guard.bump();
        if !connected {
            return;
        }
        now_tick_secs.set(now_secs());
        spawn(async move {
            loop {
                crate::platform::timer::sleep_ms(1000).await;
                if ticker_guard.is_stale(stamp) {
                    break;
                }
                now_tick_secs.set(now_secs());
            }
        });
    }));

    let text = match phase {
        CallPhase::Idle => String::new(),
        CallPhase::IncomingCall => match call_type {
            Some(CallType::Video) => "Incoming video call…".to_string(),
            _ => "Incoming voice call…".to_string(),
        },
        CallPhase::Offering => "Calling…".to_string(),
        CallPhase::Connecting => "Connecting…".to_string(),
        CallPhase::Connected => {
            let now = *now_tick_secs.read();
            let anchor = connected_at_secs.or(started_at_secs).unwrap_or(now);
            format_call_duration(now.saturating_sub(anchor))
        }
        CallPhase::Ended => end_reason
            .filter(|r| !r.trim().is_empty())
            .unwrap_or_else(|| "Call ended".to_string()),
    };

    rsx! {
        span { class: "{class}", "{text}" }
    }
}

/// Isolated mic-mute toggle button subscribing only to `muted` so toggling
/// microphone mute never re-renders `ActiveCallOverlay` or `<video>` elements.
#[component]
fn CallMuteButton(muted: Signal<bool>, compact: bool) -> Element {
    let mut muted = muted;
    let toast = consume_toast();
    let is_muted = *muted.read();
    let button_class = if compact {
        if is_muted {
            "w-9 h-9 rounded-full bg-destructive/15 text-destructive hover:bg-destructive/25 flex items-center justify-center transition cursor-pointer"
        } else {
            "w-9 h-9 rounded-full bg-muted text-foreground hover:bg-accent flex items-center justify-center transition cursor-pointer"
        }
    } else if is_muted {
        "w-12 h-12 rounded-full bg-destructive/15 text-destructive border border-destructive/30 hover:bg-destructive/25 flex items-center justify-center transition cursor-pointer"
    } else {
        "w-12 h-12 rounded-full bg-muted text-foreground border border-border hover:bg-accent flex items-center justify-center transition cursor-pointer"
    };
    let icon_class = if compact { "w-4 h-4" } else { "w-5 h-5" };
    let aria_label = if is_muted {
        "Unmute microphone"
    } else {
        "Mute microphone"
    };
    let title = if compact {
        if is_muted { "Unmute" } else { "Mute" }
    } else {
        aria_label
    };

    rsx! {
        button {
            r#type: "button",
            aria_label: "{aria_label}",
            title: "{title}",
            class: "{button_class}",
            onclick: move |_| {
                let t = toast;
                spawn(async move {
                    match call_store::toggle_mute().await {
                        Ok(next) => muted.set(next),
                        Err(err) => {
                            t.error(
                                "Microphone error".to_string(),
                                ToastOptions::new()
                                    .description(err)
                                    .duration(Duration::from_secs(3)),
                            );
                        }
                    }
                });
            },
            if is_muted {
                MicrophoneOffIcon { class: icon_class.to_string() }
            } else {
                MicrophoneIcon { class: icon_class.to_string() }
            }
        }
    }
}

/// Global WebRTC NIP-AC call overlay (expanded modal + minimized floating pill).
#[component]
pub fn ActiveCallOverlay() -> Element {
    let toast = consume_toast();
    let state = call_store::ACTIVE_CALL.read().clone();

    // Isolated local mic-mute signal: NEVER `.read()` inside `ActiveCallOverlay` so
    // mute toggles only re-render `CallMuteButton` and never blink `<video>` tiles.
    let mut local_muted = use_signal(call_store::is_local_muted);
    let mut show_device_picker = use_signal(|| false);
    let mut devices = use_signal(Vec::<MediaDeviceSummary>::new);
    let mut devices_loading = use_signal(|| false);
    let mut devices_error = use_signal(|| Option::<String>::None);
    #[cfg(feature = "mobile_platform")]
    let mut audio_route = use_signal(|| "speaker".to_string());

    let attach_guard = use_stale_guard();

    // 1. Reset transient picker/mute UI state across call transitions.
    //    (WebRTC bridge events are drained exclusively by `call_store`'s 50ms pump.)
    let call_id_dep = state.call_id.clone();
    let phase_dep = state.phase;
    use_effect(use_reactive(
        (&call_id_dep, &phase_dep),
        move |(_cid, phase)| {
            if phase == CallPhase::Idle {
                show_device_picker.set(false);
                if *local_muted.peek() {
                    local_muted.set(false);
                }
            } else {
                let live_muted = call_store::is_local_muted();
                if *local_muted.peek() != live_muted {
                    local_muted.set(live_muted);
                }
            }
        },
    ));

    // 2. Re-attach local/remote media streams whenever peers, layout, or video state changes.
    let should_attach = matches!(
        state.phase,
        CallPhase::Offering | CallPhase::Connecting | CallPhase::Connected
    );
    let attach_sig = format!(
        "{:?}|{}|{}|{}|{}",
        state.phase,
        state.is_video_enabled,
        state.is_screen_sharing,
        state.is_minimized,
        state
            .peers
            .iter()
            .map(|p| format!("{}:{}:{}", p.pubkey, p.has_remote_video, p.connection_state))
            .collect::<Vec<_>>()
            .join(",")
    );
    use_effect(use_reactive(
        (&should_attach, &attach_sig),
        move |(attach_now, _sig)| {
            let stamp = attach_guard.bump();
            if !attach_now {
                return;
            }
            spawn(async move {
                crate::platform::timer::sleep_ms(40).await;
                if attach_guard.is_stale(stamp) {
                    return;
                }
                let remote_ids: Vec<(String, String)> = call_store::ACTIVE_CALL
                    .peek()
                    .peers
                    .iter()
                    .map(|p| (p.pubkey.clone(), remote_media_element_id(&p.pubkey)))
                    .collect();
                if let Err(err) =
                    webrtc::attach_media_elements(LOCAL_VIDEO_ELEMENT_ID, &remote_ids).await
                {
                    log::debug!("WebRTC attach_media_elements skipped: {err}");
                }
            });
        },
    ));

    if state.phase == CallPhase::Idle {
        return rsx! {};
    }

    let (title, primary_peer) = call_title_and_primary(&state);
    let is_video_call = state.call_type == Some(CallType::Video);
    let has_any_video = is_video_call
        || state.is_video_enabled
        || state.is_screen_sharing
        || state.peers.iter().any(|p| p.has_remote_video);

    // ── Minimized Floating Pill (survives route navigation) ─────────────────
    if state.is_minimized {
        let toast_accept = toast;
        let toast_reject = toast;
        let is_incoming = state.phase == CallPhase::IncomingCall;
        let is_ended = state.phase == CallPhase::Ended;
        let dot_class = match state.phase {
            CallPhase::Connected => "w-2 h-2 rounded-full bg-emerald-500 animate-pulse shrink-0",
            CallPhase::IncomingCall => "w-2 h-2 rounded-full bg-blue-500 animate-ping shrink-0",
            CallPhase::Ended => "w-2 h-2 rounded-full bg-muted-foreground shrink-0",
            _ => "w-2 h-2 rounded-full bg-amber-500 animate-pulse shrink-0",
        };

        return rsx! {
            // Keep hidden remote audio elements live so call audio never drops while minimized.
            div { class: "hidden", aria_hidden: "true",
                video {
                    id: LOCAL_VIDEO_ELEMENT_ID,
                    autoplay: true,
                    playsinline: true,
                    muted: true,
                }
                for peer in &state.peers {
                    audio {
                        key: "min-audio-{peer.pubkey}",
                        id: "{remote_media_element_id(&peer.pubkey)}",
                        autoplay: true,
                    }
                }
            }

            div {
                class: "fixed bottom-20 right-4 z-40 w-[calc(100vw-2rem)] max-w-[356px] rounded-2xl bg-card/95 backdrop-blur-xl border border-border shadow-2xl px-3 py-2.5 flex items-center gap-2.5",
                role: "region",
                aria_label: "Active call mini bar",

                button {
                    r#type: "button",
                    class: "flex items-center gap-2.5 min-w-0 flex-1 text-left cursor-pointer group",
                    onclick: move |_| call_store::set_minimized(false),
                    if let Some((ref pk, ref pic)) = primary_peer {
                        UserAvatar {
                            picture: pic.clone(),
                            name: title.clone(),
                            class: "w-9 h-9 rounded-full shrink-0".to_string(),
                            author_pubkey: Some(pk.clone()),
                        }
                    } else {
                        div { class: "w-9 h-9 rounded-full bg-primary/15 text-primary flex items-center justify-center shrink-0",
                            UsersIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                    div { class: "min-w-0 flex-1",
                        div { class: "flex items-center gap-1.5",
                            span { class: "{dot_class}" }
                            span { class: "text-xs font-semibold text-foreground truncate group-hover:text-primary transition",
                                "{title}"
                            }
                        }
                        div { class: "flex items-center gap-1.5 text-[11px] text-muted-foreground tabular-nums",
                            CallStatusText {
                                phase: state.phase,
                                call_type: state.call_type,
                                started_at_secs: state.started_at_secs,
                                connected_at_secs: state.connected_at_secs,
                                end_reason: state.end_reason.clone(),
                                class: "truncate".to_string(),
                            }
                            if state.ice_transport_relay_only {
                                span { class: "px-1.5 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[10px] font-semibold shrink-0",
                                    "TURN"
                                }
                            }
                        }
                    }
                }

                div { class: "flex items-center gap-1.5 shrink-0",
                    if is_incoming {
                        button {
                            r#type: "button",
                            aria_label: "Accept call",
                            title: "Accept",
                            class: "w-9 h-9 rounded-full bg-emerald-600 hover:bg-emerald-700 text-white flex items-center justify-center transition cursor-pointer",
                            onclick: move |_| {
                                let t = toast_accept;
                                call_store::set_minimized(false);
                                spawn(async move {
                                    if let Err(err) = call_store::accept_incoming_call().await {
                                        t.error(
                                            "Couldn't accept call".to_string(),
                                            ToastOptions::new()
                                                .description(err)
                                                .duration(Duration::from_secs(4)),
                                        );
                                    }
                                });
                            },
                            PhoneCallIcon { class: "w-4 h-4".to_string() }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Decline call",
                            title: "Decline",
                            class: "w-9 h-9 rounded-full bg-destructive text-destructive-foreground hover:bg-destructive/90 flex items-center justify-center transition cursor-pointer",
                            onclick: move |_| {
                                let t = toast_reject;
                                spawn(async move {
                                    if let Err(err) = call_store::reject_incoming_call(Some("declined")).await {
                                        t.error(
                                            "Couldn't decline call".to_string(),
                                            ToastOptions::new()
                                                .description(err)
                                                .duration(Duration::from_secs(4)),
                                        );
                                    }
                                });
                            },
                            PhoneOffIcon { class: "w-4 h-4".to_string() }
                        }
                    } else if is_ended {
                        button {
                            r#type: "button",
                            aria_label: "Dismiss call",
                            title: "Dismiss",
                            class: "w-9 h-9 rounded-full bg-muted text-foreground hover:bg-accent flex items-center justify-center transition cursor-pointer",
                            onclick: move |_| call_store::dismiss_ended_call(),
                            XIcon { class: "w-4 h-4".to_string() }
                        }
                    } else {
                        CallMuteButton {
                            muted: local_muted,
                            compact: true,
                        }
                        button {
                            r#type: "button",
                            aria_label: "Expand call view",
                            title: "Expand call",
                            class: "w-9 h-9 rounded-full bg-muted text-foreground hover:bg-accent flex items-center justify-center transition cursor-pointer",
                            onclick: move |_| call_store::set_minimized(false),
                            MaximizeIcon { class: "w-4 h-4".to_string() }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Hang up call",
                            title: "Hang up",
                            class: "w-9 h-9 rounded-full bg-destructive text-destructive-foreground hover:bg-destructive/90 flex items-center justify-center transition cursor-pointer",
                            onclick: move |_| {
                                spawn(async move {
                                    call_store::hangup_call(Some("user_hangup")).await;
                                });
                            },
                            PhoneOffIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
            }
        };
    }

    // ── Expanded Modal View (accessible crates/ui Modal) ───────────────────
    let is_incoming = state.phase == CallPhase::IncomingCall;
    let is_ended = state.phase == CallPhase::Ended;
    let (modal_size, modal_class) = if !is_incoming && has_any_video {
        (
            None,
            Some("w-full max-w-4xl rounded-3xl overflow-hidden flex flex-col".to_string()),
        )
    } else {
        (
            Some(ModalSize::Xl),
            Some("rounded-3xl overflow-hidden flex flex-col".to_string()),
        )
    };
    let modal_label = if is_incoming {
        format!("Incoming call from {title}")
    } else {
        format!("Active call with {title}")
    };

    let (qual_dot, qual_pill, qual_label) = quality_badge_style(&state.connection_quality);
    let show_picker = *show_device_picker.read();
    let device_list = devices.read().clone();
    let audio_devices: Vec<MediaDeviceSummary> = device_list
        .iter()
        .filter(|d| d.kind == "audioinput")
        .cloned()
        .collect();
    #[cfg(not(feature = "mobile_platform"))]
    let audio_output_devices: Vec<MediaDeviceSummary> = device_list
        .iter()
        .filter(|d| d.kind == "audiooutput")
        .cloned()
        .collect();
    let video_devices: Vec<MediaDeviceSummary> = device_list
        .iter()
        .filter(|d| d.kind == "videoinput")
        .cloned()
        .collect();

    let toast_accept = toast;
    let toast_reject = toast;
    let toast_video = toast;
    #[cfg(not(feature = "mobile_platform"))]
    let toast_screen = toast;
    let toast_audio_dev = toast;
    #[cfg(not(feature = "mobile_platform"))]
    let toast_audio_out_dev = toast;
    let toast_video_dev = toast;

    rsx! {
        Modal {
            open: true,
            dismissible: !is_incoming,
            label: Some(modal_label),
            size: modal_size,
            class: modal_class,
            on_close: move |_| {
                let phase = call_store::ACTIVE_CALL.peek().phase;
                if phase == CallPhase::Ended {
                    call_store::dismiss_ended_call();
                } else {
                    call_store::set_minimized(true);
                }
            },

            // ── Top Header ─────────────────────────────────────────────────
            div { class: "flex items-center justify-between gap-3 px-5 py-3.5 border-b border-border bg-card shrink-0",
                div { class: "flex items-center gap-2.5 min-w-0 flex-1",
                    div { class: "w-9 h-9 rounded-xl bg-primary/12 text-primary border border-primary/20 flex items-center justify-center shrink-0",
                        if is_video_call || has_any_video {
                            VideoIcon { class: "w-4 h-4".to_string() }
                        } else {
                            PhoneCallIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                    div { class: "min-w-0 flex-1",
                        div { class: "flex items-center gap-2 flex-wrap",
                            h2 { class: "text-sm sm:text-base font-bold text-foreground truncate",
                                "{title}"
                            }
                            if state.is_group {
                                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[10px] font-semibold",
                                    UsersIcon { class: "w-3 h-3".to_string() }
                                    "{state.peers.len() + 1}"
                                }
                            }
                        }
                        div { class: "flex items-center gap-2 flex-wrap text-xs text-muted-foreground mt-0.5",
                            CallStatusText {
                                phase: state.phase,
                                call_type: state.call_type,
                                started_at_secs: state.started_at_secs,
                                connected_at_secs: state.connected_at_secs,
                                end_reason: state.end_reason.clone(),
                                class: "tabular-nums font-medium".to_string(),
                            }
                            if !is_incoming && !is_ended && !state.connection_quality.is_empty() {
                                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full border text-[10px] font-semibold {qual_pill}",
                                    span { class: "w-1.5 h-1.5 rounded-full {qual_dot}" }
                                    "{qual_label}"
                                }
                            }
                            if state.ice_transport_relay_only {
                                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full border border-emerald-500/25 bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[10px] font-semibold",
                                    ShieldIcon { class: "w-3 h-3".to_string() }
                                    "TURN relay only"
                                }
                            }
                        }
                    }
                }

                div { class: "flex items-center gap-1.5 shrink-0",
                    {
                        #[cfg(feature = "mobile_platform")]
                        {
                            if !is_incoming && !is_ended {
                                rsx! {
                                    button {
                                        r#type: "button",
                                        aria_label: "Enter picture-in-picture",
                                        title: "Picture-in-picture",
                                        class: "px-2.5 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                        onclick: move |_| {
                                            let _ = webrtc::enter_native_call_pip();
                                        },
                                        "PiP"
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                        #[cfg(not(feature = "mobile_platform"))]
                        {
                            rsx! {}
                        }
                    }
                    if !is_ended {
                        button {
                            r#type: "button",
                            aria_label: "Minimize call",
                            title: "Minimize to floating bar",
                            class: "p-2 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| call_store::set_minimized(true),
                            MinimizeIcon { class: "w-4 h-4".to_string() }
                        }
                    } else {
                        button {
                            r#type: "button",
                            aria_label: "Dismiss call overlay",
                            title: "Close",
                            class: "p-2 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| call_store::dismiss_ended_call(),
                            XIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
            }

            // ── Proxy / Tor IP-Leak Warning Banner ─────────────────────────
            if state.proxy_warning_active {
                div { class: "px-5 py-2.5 border-b border-amber-500/30 bg-amber-500/10 flex items-start justify-between gap-3 text-xs text-amber-800 dark:text-amber-200",
                    div { class: "flex items-start gap-2 min-w-0",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                        span { class: "leading-relaxed",
                            "Proxy/Tor is active without TURN-only mode — P2P WebRTC may expose your direct IP. Enable TURN-only in Privacy Settings."
                        }
                    }
                    Link {
                        to: Route::SettingsPrivacy {},
                        onclick: move |_| call_store::set_minimized(true),
                        class: "shrink-0 font-semibold underline hover:opacity-80",
                        "Privacy Settings"
                    }
                }
            }

            // ── Main Stage ─────────────────────────────────────────────────
            if is_incoming {
                div { class: "px-6 py-10 flex flex-col items-center justify-center text-center space-y-6 bg-background/60",
                    div { class: "relative flex items-center justify-center",
                        span { class: "absolute w-28 h-28 rounded-full bg-emerald-500/20 animate-ping" }
                        if let Some((ref pk, ref pic)) = primary_peer {
                            UserAvatar {
                                picture: pic.clone(),
                                name: title.clone(),
                                class: "relative w-24 h-24 rounded-full ring-4 ring-emerald-500/40 shadow-xl".to_string(),
                                author_pubkey: Some(pk.clone()),
                            }
                        } else {
                            div { class: "relative w-24 h-24 rounded-full bg-primary/15 text-primary flex items-center justify-center ring-4 ring-emerald-500/40",
                                UsersIcon { class: "w-10 h-10".to_string() }
                            }
                        }
                    }

                    div { class: "space-y-1.5 max-w-sm",
                        div { class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-primary/12 text-primary border border-primary/20 text-xs font-semibold",
                            if is_video_call {
                                VideoIcon { class: "w-3.5 h-3.5".to_string() }
                                span { "Incoming Video Call" }
                            } else {
                                PhoneCallIcon { class: "w-3.5 h-3.5".to_string() }
                                span { "Incoming Voice Call" }
                            }
                        }
                        h3 { class: "text-xl font-bold text-foreground truncate", "{title}" }
                        if let Some(ref caller_pk) = state.caller_pubkey {
                            p { class: "text-xs font-mono text-muted-foreground",
                                "{format_npub_short(caller_pk)}"
                            }
                        }
                    }

                    div { class: "flex items-center justify-center gap-6 pt-2",
                        button {
                            r#type: "button",
                            aria_label: "Decline incoming call",
                            class: "inline-flex items-center gap-2 px-6 py-3 rounded-full bg-destructive text-destructive-foreground hover:bg-destructive/90 text-sm font-semibold shadow-lg transition cursor-pointer",
                            onclick: move |_| {
                                let t = toast_reject;
                                spawn(async move {
                                    if let Err(err) =
                                        call_store::reject_incoming_call(Some("declined")).await
                                    {
                                        t.error(
                                            "Couldn't decline call".to_string(),
                                            ToastOptions::new()
                                                .description(err)
                                                .duration(Duration::from_secs(4)),
                                        );
                                    }
                                });
                            },
                            PhoneOffIcon { class: "w-5 h-5".to_string() }
                            span { "Decline" }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Accept incoming call",
                            class: "inline-flex items-center gap-2 px-6 py-3 rounded-full bg-emerald-600 hover:bg-emerald-700 text-white text-sm font-semibold shadow-lg transition cursor-pointer",
                            onclick: move |_| {
                                let t = toast_accept;
                                spawn(async move {
                                    if let Err(err) = call_store::accept_incoming_call().await {
                                        t.error(
                                            "Couldn't accept call".to_string(),
                                            ToastOptions::new()
                                                .description(err)
                                                .duration(Duration::from_secs(4)),
                                        );
                                    }
                                });
                            },
                            if is_video_call {
                                VideoIcon { class: "w-5 h-5".to_string() }
                            } else {
                                PhoneCallIcon { class: "w-5 h-5".to_string() }
                            }
                            span { "Accept" }
                        }
                    }
                }
            } else {
                div { class: "p-4 sm:p-5 bg-background/60 flex-1 space-y-4 relative",
                    if has_any_video {
                        CallVideoStage {
                            peers: state.peers.clone(),
                            is_video_enabled: state.is_video_enabled,
                            is_screen_sharing: state.is_screen_sharing,
                        }
                    } else {
                        CallAudioStage {
                            peers: state.peers.clone(),
                            phase: state.phase,
                            call_type: state.call_type,
                            title: title.clone(),
                            started_at_secs: state.started_at_secs,
                            connected_at_secs: state.connected_at_secs,
                            end_reason: state.end_reason.clone(),
                        }
                    }

                    // Device picker popover anchored above controls
                    if show_picker {
                        PopoverBackdrop {
                            on_close: move |_| show_device_picker.set(false),
                            z_class: "z-30".to_string(),
                        }
                        div {
                            class: "absolute right-4 bottom-20 z-40 w-72 max-w-[calc(100%-2rem)] rounded-2xl border border-border bg-card/95 backdrop-blur-xl shadow-2xl p-3.5 space-y-3 text-xs",
                            onclick: move |e| e.stop_propagation(),
                            div { class: "flex items-center justify-between gap-2 pb-2 border-b border-border/60",
                                span { class: "font-semibold text-foreground", "Audio & Video Devices" }
                                button {
                                    r#type: "button",
                                    aria_label: "Close device picker",
                                    class: "p-1 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                    onclick: move |_| show_device_picker.set(false),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                            if *devices_loading.read() {
                                p { class: "text-muted-foreground py-2", "Enumerating devices…" }
                            } else if let Some(ref err) = *devices_error.read() {
                                p { class: "text-destructive py-1", "{err}" }
                            } else {
                                div { class: "space-y-2.5 max-h-60 overflow-y-auto",
                                    div { class: "space-y-1",
                                        div { class: "text-[11px] font-semibold uppercase tracking-wide text-muted-foreground",
                                            "Microphones"
                                        }
                                        if audio_devices.is_empty() {
                                            p { class: "text-muted-foreground text-[11px]", "No microphones detected" }
                                        } else {
                                            for dev in &audio_devices {
                                                {
                                                    let dev_id = dev.device_id.clone();
                                                    let selected = state.selected_audio_device.as_deref() == Some(dev.device_id.as_str());
                                                    let label = if dev.label.trim().is_empty() {
                                                        "Default microphone".to_string()
                                                    } else {
                                                        dev.label.clone()
                                                    };
                                                    let t = toast_audio_dev;
                                                    rsx! {
                                                        button {
                                                            key: "aud-{dev.device_id}",
                                                            r#type: "button",
                                                            class: if selected {
                                                                "w-full px-2.5 py-1.5 rounded-lg bg-primary/12 text-primary font-semibold flex items-center justify-between gap-2 text-left cursor-pointer"
                                                            } else {
                                                                "w-full px-2.5 py-1.5 rounded-lg hover:bg-accent text-foreground flex items-center justify-between gap-2 text-left cursor-pointer"
                                                            },
                                                            onclick: move |_| {
                                                                let id = dev_id.clone();
                                                                show_device_picker.set(false);
                                                                spawn(async move {
                                                                    if let Err(err) = call_store::switch_audio_device(id).await {
                                                                        t.error(
                                                                            "Couldn't switch microphone".to_string(),
                                                                            ToastOptions::new()
                                                                                .description(err)
                                                                                .duration(Duration::from_secs(4)),
                                                                        );
                                                                    }
                                                                });
                                                            },
                                                            span { class: "truncate", "{label}" }
                                                            if selected {
                                                                CheckIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Speakers (`audiooutput` via `setSinkId` on Web / Desktop when supported)
                                    {
                                        #[cfg(not(feature = "mobile_platform"))]
                                        {
                                            if !audio_output_devices.is_empty() {
                                                rsx! {
                                                    div { class: "space-y-1 pt-2 border-t border-border/60",
                                                        div { class: "text-[11px] font-semibold uppercase tracking-wide text-muted-foreground",
                                                            "Speakers"
                                                        }
                                                        for dev in &audio_output_devices {
                                                            {
                                                                let dev_id = dev.device_id.clone();
                                                                let selected = state.selected_audio_output_device.as_deref() == Some(dev.device_id.as_str());
                                                                let label = if dev.label.trim().is_empty() {
                                                                    "Default speaker".to_string()
                                                                } else {
                                                                    dev.label.clone()
                                                                };
                                                                let t = toast_audio_out_dev;
                                                                rsx! {
                                                                    button {
                                                                        key: "spk-{dev.device_id}",
                                                                        r#type: "button",
                                                                        class: if selected {
                                                                            "w-full px-2.5 py-1.5 rounded-lg bg-primary/12 text-primary font-semibold flex items-center justify-between gap-2 text-left cursor-pointer"
                                                                        } else {
                                                                            "w-full px-2.5 py-1.5 rounded-lg hover:bg-accent text-foreground flex items-center justify-between gap-2 text-left cursor-pointer"
                                                                        },
                                                                        onclick: move |_| {
                                                                            let id = dev_id.clone();
                                                                            show_device_picker.set(false);
                                                                            spawn(async move {
                                                                                if let Err(err) = call_store::switch_audio_output_device(id).await {
                                                                                    t.error(
                                                                                        "Couldn't switch speaker".to_string(),
                                                                                        ToastOptions::new()
                                                                                            .description(err)
                                                                                            .duration(Duration::from_secs(4)),
                                                                                    );
                                                                                }
                                                                            });
                                                                        },
                                                                        span { class: "truncate", "{label}" }
                                                                        if selected {
                                                                            CheckIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            } else {
                                                rsx! {}
                                            }
                                        }
                                        #[cfg(feature = "mobile_platform")]
                                        {
                                            rsx! {}
                                        }
                                    }

                                    div { class: "space-y-1 pt-2 border-t border-border/60",
                                        div { class: "text-[11px] font-semibold uppercase tracking-wide text-muted-foreground",
                                            "Cameras"
                                        }
                                        if video_devices.is_empty() {
                                            p { class: "text-muted-foreground text-[11px]", "No cameras detected" }
                                        } else {
                                            for dev in &video_devices {
                                                {
                                                    let dev_id = dev.device_id.clone();
                                                    let selected = state.selected_video_device.as_deref() == Some(dev.device_id.as_str());
                                                    let label = if dev.label.trim().is_empty() {
                                                        "Default camera".to_string()
                                                    } else {
                                                        dev.label.clone()
                                                    };
                                                    let t = toast_video_dev;
                                                    rsx! {
                                                        button {
                                                            key: "vid-{dev.device_id}",
                                                            r#type: "button",
                                                            class: if selected {
                                                                "w-full px-2.5 py-1.5 rounded-lg bg-primary/12 text-primary font-semibold flex items-center justify-between gap-2 text-left cursor-pointer"
                                                            } else {
                                                                "w-full px-2.5 py-1.5 rounded-lg hover:bg-accent text-foreground flex items-center justify-between gap-2 text-left cursor-pointer"
                                                            },
                                                            onclick: move |_| {
                                                                let id = dev_id.clone();
                                                                show_device_picker.set(false);
                                                                spawn(async move {
                                                                    if let Err(err) = call_store::switch_video_device(id).await {
                                                                        t.error(
                                                                            "Couldn't switch camera".to_string(),
                                                                            ToastOptions::new()
                                                                                .description(err)
                                                                                .duration(Duration::from_secs(4)),
                                                                        );
                                                                    }
                                                                });
                                                            },
                                                            span { class: "truncate", "{label}" }
                                                            if selected {
                                                                CheckIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // ── Bottom Call Control Bar ────────────────────────────
                    div { class: "flex items-center justify-center flex-wrap gap-2.5 pt-1",
                        if is_ended {
                            button {
                                r#type: "button",
                                class: "px-5 py-2.5 rounded-full bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer",
                                onclick: move |_| call_store::dismiss_ended_call(),
                                "Dismiss"
                            }
                        } else {
                            // Mute / Unmute Mic (isolated leaf component so toggling never blinks `<video>`)
                            CallMuteButton {
                                muted: local_muted,
                                compact: false,
                            }

                            // Toggle Camera
                            button {
                                r#type: "button",
                                aria_label: if state.is_video_enabled { "Turn camera off" } else { "Turn camera on" },
                                title: if state.is_video_enabled { "Turn camera off" } else { "Turn camera on" },
                                class: if state.is_video_enabled {
                                    "w-12 h-12 rounded-full bg-primary text-primary-foreground hover:bg-primary/90 flex items-center justify-center transition cursor-pointer"
                                } else {
                                    "w-12 h-12 rounded-full bg-muted text-foreground border border-border hover:bg-accent flex items-center justify-center transition cursor-pointer"
                                },
                                onclick: move |_| {
                                    let t = toast_video;
                                    spawn(async move {
                                        if let Err(err) = call_store::toggle_video().await {
                                            t.error(
                                                "Camera toggle failed".to_string(),
                                                ToastOptions::new()
                                                    .description(err)
                                                    .duration(Duration::from_secs(3)),
                                            );
                                        }
                                    });
                                },
                                VideoIcon { class: "w-5 h-5".to_string() }
                            }

                            // Screen Share (Web / Desktop only)
                            {
                                #[cfg(not(feature = "mobile_platform"))]
                                {
                                    let sharing = state.is_screen_sharing;
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            aria_label: if sharing { "Stop screen sharing" } else { "Share screen" },
                                            title: if sharing { "Stop sharing screen" } else { "Share screen" },
                                            class: if sharing {
                                                "w-12 h-12 rounded-full bg-primary text-primary-foreground hover:bg-primary/90 flex items-center justify-center transition cursor-pointer"
                                            } else {
                                                "w-12 h-12 rounded-full bg-muted text-foreground border border-border hover:bg-accent flex items-center justify-center transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                let t = toast_screen;
                                                spawn(async move {
                                                    if let Err(err) = call_store::toggle_screen_share().await {
                                                        t.error(
                                                            "Screen share unavailable".to_string(),
                                                            ToastOptions::new()
                                                                .description(err)
                                                                .duration(Duration::from_secs(3)),
                                                        );
                                                    }
                                                });
                                            },
                                            PanelsIcon { class: "w-5 h-5".to_string() }
                                        }
                                    }
                                }
                                #[cfg(feature = "mobile_platform")]
                                {
                                    rsx! {}
                                }
                            }

                            // Android Speaker / Earpiece / Bluetooth Audio Route Toggle
                            {
                                #[cfg(feature = "mobile_platform")]
                                {
                                    let route_now = audio_route.read().clone();
                                    let route_lbl = audio_route_label(&route_now);
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            aria_label: "Switch audio output route",
                                            title: "Audio route: {route_lbl}",
                                            class: "h-12 px-3.5 rounded-full bg-muted text-foreground border border-border hover:bg-accent inline-flex items-center gap-1.5 text-xs font-semibold transition cursor-pointer",
                                            onclick: move |_| {
                                                let cur = audio_route.peek().clone();
                                                let next = next_audio_route(&cur);
                                                webrtc::set_native_audio_route(next);
                                                audio_route.set(next.to_string());
                                            },
                                            VolumeIcon { class: "w-4 h-4".to_string() }
                                            span { "{route_lbl}" }
                                        }
                                    }
                                }
                                #[cfg(not(feature = "mobile_platform"))]
                                {
                                    rsx! {}
                                }
                            }

                            // Audio / Video Device Picker
                            button {
                                r#type: "button",
                                aria_label: "Select microphone or camera",
                                title: "Audio & video devices",
                                class: if show_picker {
                                    "w-12 h-12 rounded-full bg-accent text-foreground border border-border flex items-center justify-center transition cursor-pointer"
                                } else {
                                    "w-12 h-12 rounded-full bg-muted text-foreground border border-border hover:bg-accent flex items-center justify-center transition cursor-pointer"
                                },
                                onclick: move |_| {
                                    let next = !*show_device_picker.peek();
                                    show_device_picker.set(next);
                                    if next {
                                        devices_loading.set(true);
                                        devices_error.set(None);
                                        spawn(async move {
                                            match webrtc::list_media_devices().await {
                                                Ok(list) => devices.set(list),
                                                Err(err) => devices_error.set(Some(err)),
                                            }
                                            devices_loading.set(false);
                                        });
                                    }
                                },
                                SettingsIcon { class: "w-5 h-5".to_string() }
                            }

                            // Hang Up
                            button {
                                r#type: "button",
                                aria_label: "Hang up call",
                                title: "Hang up",
                                class: "w-14 h-12 rounded-full bg-destructive text-destructive-foreground hover:bg-destructive/90 shadow-lg flex items-center justify-center transition cursor-pointer",
                                onclick: move |_| {
                                    spawn(async move {
                                        call_store::hangup_call(Some("user_hangup")).await;
                                    });
                                },
                                PhoneOffIcon { class: "w-5 h-5".to_string() }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Dedicated memoized video tile stage: receives only structural media props
/// (no local mic-mute flag, quality badge, or 1-second timer) so `<video>` tiles
/// never re-render or blink on mute toggles or timer ticks.
#[component]
fn CallVideoStage(
    peers: Vec<CallPeerState>,
    is_video_enabled: bool,
    is_screen_sharing: bool,
) -> Element {
    let peer_count = peers.len();
    let grid_class = match peer_count {
        0 | 1 => "grid-cols-1",
        2..=4 => "grid-cols-1 sm:grid-cols-2",
        _ => "grid-cols-2 sm:grid-cols-3",
    };
    let local_active = is_video_enabled || is_screen_sharing;

    rsx! {
        div { class: "relative rounded-2xl bg-muted/40 border border-border overflow-hidden min-h-[280px] sm:min-h-[380px] flex flex-col",
            if peers.is_empty() {
                div { class: "flex-1 flex flex-col items-center justify-center p-8 text-center text-sm text-muted-foreground",
                    "Waiting for peer to join…"
                }
            } else {
                div { class: "grid {grid_class} gap-2 p-2 flex-1 min-h-[280px] sm:min-h-[380px]",
                    for peer in &peers {
                        {
                            let (name, pic) = resolve_peer_identity(&peer.pubkey);
                            let el_id = remote_media_element_id(&peer.pubkey);
                            let video_class = if peer.has_remote_video {
                                "w-full h-full object-cover"
                            } else {
                                "w-0 h-0 opacity-0 absolute pointer-events-none"
                            };
                            rsx! {
                                div {
                                    key: "vtile-{peer.pubkey}",
                                    class: "relative rounded-xl overflow-hidden bg-card border border-border/70 min-h-[220px] flex items-center justify-center",
                                    video {
                                        id: "{el_id}",
                                        class: "{video_class}",
                                        autoplay: true,
                                        playsinline: true,
                                    }
                                    if !peer.has_remote_video {
                                        div { class: "flex flex-col items-center justify-center gap-2.5 p-6 text-center",
                                            UserAvatar {
                                                picture: pic,
                                                name: name.clone(),
                                                class: "w-20 h-20 rounded-full ring-2 ring-border shadow-md".to_string(),
                                                author_pubkey: Some(peer.pubkey.clone()),
                                            }
                                            div { class: "space-y-0.5",
                                                div { class: "text-sm font-semibold text-foreground", "{name}" }
                                                if !peer.connection_state.is_empty() {
                                                    div { class: "text-[11px] text-muted-foreground capitalize",
                                                        "{peer.connection_state}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    // Remote mic-mute badges are omitted until standardized in NIP-AC
                                    // signaling (browser `track.onmute` reflects RTP jitter, not sender mute).
                                    div { class: "absolute left-2 bottom-2 right-2 flex items-center justify-between gap-2 pointer-events-none",
                                        span { class: "inline-flex items-center gap-1.5 px-2 py-0.5 rounded-lg bg-background/80 backdrop-blur-xs border border-border/60 text-[11px] font-medium text-foreground truncate max-w-[75%]",
                                            span { class: "truncate", "{name}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Local self-view inset (always keeps `<video id="nb-call-local-video">` mounted)
            div {
                class: if local_active {
                    "absolute right-3 bottom-3 w-28 sm:w-40 aspect-video rounded-xl overflow-hidden border border-border bg-card shadow-xl"
                } else {
                    "hidden"
                },
                video {
                    id: LOCAL_VIDEO_ELEMENT_ID,
                    class: "w-full h-full object-cover",
                    autoplay: true,
                    playsinline: true,
                    muted: true,
                }
                span { class: "absolute left-1.5 bottom-1 px-1.5 py-0.5 rounded-md bg-background/80 text-[10px] font-semibold text-foreground backdrop-blur-xs",
                    if is_screen_sharing { "Screen" } else { "You" }
                }
            }
        }
    }
}

#[component]
fn CallAudioStage(
    peers: Vec<CallPeerState>,
    phase: CallPhase,
    call_type: Option<CallType>,
    title: String,
    started_at_secs: Option<u64>,
    connected_at_secs: Option<u64>,
    end_reason: Option<String>,
) -> Element {
    let connected = phase == CallPhase::Connected;
    rsx! {
        div { class: "rounded-2xl bg-muted/35 border border-border/70 px-6 py-10 flex flex-col items-center justify-center text-center space-y-5 min-h-[260px]",
            // Keep media elements mounted so audio tracks play seamlessly and camera toggle attaches immediately.
            div { class: "hidden", aria_hidden: "true",
                video {
                    id: LOCAL_VIDEO_ELEMENT_ID,
                    autoplay: true,
                    playsinline: true,
                    muted: true,
                }
                for peer in &peers {
                    audio {
                        key: "aud-el-{peer.pubkey}",
                        id: "{remote_media_element_id(&peer.pubkey)}",
                        autoplay: true,
                    }
                }
            }

            if peers.len() <= 1 {
                if let Some(peer) = peers.first() {
                    {
                        let (name, pic) = resolve_peer_identity(&peer.pubkey);
                        let ring_class = if connected {
                            "w-24 h-24 rounded-full ring-4 ring-emerald-500/35 shadow-xl"
                        } else {
                            "w-24 h-24 rounded-full ring-4 ring-primary/25 shadow-xl animate-pulse"
                        };
                        rsx! {
                            div { class: "flex flex-col items-center space-y-3",
                                UserAvatar {
                                    picture: pic,
                                    name: name.clone(),
                                    class: ring_class.to_string(),
                                    author_pubkey: Some(peer.pubkey.clone()),
                                }
                                div { class: "space-y-1",
                                    h3 { class: "text-lg font-bold text-foreground", "{name}" }
                                    p { class: "text-xs text-muted-foreground tabular-nums",
                                        CallStatusText {
                                            phase,
                                            call_type,
                                            started_at_secs,
                                            connected_at_secs,
                                            end_reason: end_reason.clone(),
                                            class: String::new(),
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    div { class: "space-y-1",
                        h3 { class: "text-lg font-bold text-foreground", "{title}" }
                        p { class: "text-xs text-muted-foreground tabular-nums",
                            CallStatusText {
                                phase,
                                call_type,
                                started_at_secs,
                                connected_at_secs,
                                end_reason: end_reason.clone(),
                                class: String::new(),
                            }
                        }
                    }
                }
            } else {
                div { class: "w-full space-y-4",
                    div { class: "space-y-1",
                        h3 { class: "text-base font-bold text-foreground", "{title}" }
                        p { class: "text-xs text-muted-foreground tabular-nums",
                            CallStatusText {
                                phase,
                                call_type,
                                started_at_secs,
                                connected_at_secs,
                                end_reason,
                                class: String::new(),
                            }
                        }
                    }
                    div { class: "grid grid-cols-2 sm:grid-cols-3 gap-3",
                        for peer in &peers {
                            {
                                let (name, pic) = resolve_peer_identity(&peer.pubkey);
                                rsx! {
                                    div {
                                        key: "aud-peer-{peer.pubkey}",
                                        class: "p-3 rounded-xl bg-card border border-border/70 flex flex-col items-center gap-2",
                                        UserAvatar {
                                            picture: pic,
                                            name: name.clone(),
                                            class: "w-14 h-14 rounded-full".to_string(),
                                            author_pubkey: Some(peer.pubkey.clone()),
                                        }
                                        div { class: "flex items-center gap-1 text-xs font-medium text-foreground max-w-full",
                                            span { class: "truncate", "{name}" }
                                        }
                                        if !peer.connection_state.is_empty() {
                                            span { class: "text-[10px] text-muted-foreground capitalize",
                                                "{peer.connection_state}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
