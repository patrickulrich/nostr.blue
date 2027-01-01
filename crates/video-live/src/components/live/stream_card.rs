//! Unified inline livestream embed card (`LiveStreamCard`).
//!
//! Used inside `NoteCard` (for kind-30311 reposts/feeds), `NaddrMention`,
//! `ZapStreamRenderer`, and `NostrBlueLiveStreamRenderer`.
//!
//! Subscribes O(1) to `event_cache::ADDRESSABLES` and `live_store::STREAM_LIVENESS`
//! so viewer counts and `planned -> live -> ended` transitions update live in place.

use crate::components::icons::{
    CheckCircleSolidIcon, MiniStreamCardIcon, PlaySolidIcon, VideoCameraAlt2Icon,
};
use crate::components::{
    AuthorHeader, LiveStreamPlayer, SensitiveGuard, ShareModal, ShareTarget, StreamStatus,
    UserAvatar,
};
use crate::hooks::use_author_metadata;
use crate::stores::event_cache::{self, CoordinateKey};
use crate::stores::live_store;
use crate::stores::profiles;
use crate::utils::truncate_pubkey;
use crate::utils::validation::is_valid_http_url;
use dioxus::events::MouseData;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::{Event as NostrEvent, Kind};
use nostrblue_protocol::nips::nip53::{
    parse_live_stream, LiveParticipantRole, ParsedLiveStream, StreamLivenessVerdict,
};
use nostrblue_ui::{ActionMenuPanel, ActionMenuTrigger, MENU_ITEM_CLASS};

/// Format a positive second delta into a concise live/countdown label ("2d", "3h 12m", "42m", "<1m").
pub(crate) fn format_stream_duration(secs: u64) -> String {
    if secs >= 86_400 {
        let days = secs / 86_400;
        let hours = (secs % 86_400) / 3600;
        if hours > 0 {
            format!("{days}d {hours}h")
        } else {
            format!("{days}d")
        }
    } else if secs >= 3600 {
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        if mins > 0 {
            format!("{hours}h {mins}m")
        } else {
            format!("{hours}h")
        }
    } else if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        "<1m".to_string()
    }
}

/// Build the compact timing/viewer subtitle line for a livestream card.
pub(crate) fn format_stream_subtitle(
    meta: &ParsedLiveStream,
    effective: StreamStatus,
    is_offline: bool,
    now_secs: u64,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    match effective {
        StreamStatus::Live => {
            if is_offline {
                parts.push("Stream offline".to_string());
            } else if let Some(starts) = meta.starts
                && starts > 0
                && now_secs >= starts
            {
                parts.push(format!(
                    "Started {} ago",
                    format_stream_duration(now_secs - starts)
                ));
            } else {
                parts.push("Live now".to_string());
            }
            if !is_offline
                && let Some(viewers) = meta.current_participants
                && viewers > 0
            {
                parts.push(format!("{viewers} watching"));
            }
        }
        StreamStatus::Planned => {
            if let Some(starts) = meta.starts
                && starts > now_secs
            {
                parts.push(format!("Starts in {}", format_stream_duration(starts - now_secs)));
            } else {
                parts.push("Upcoming stream".to_string());
            }
        }
        StreamStatus::Ended => {
            if meta.has_replay() {
                parts.push("Ended · Replay available".to_string());
            } else {
                parts.push("Stream ended".to_string());
            }
        }
    }
    parts.join(" · ")
}

#[component]
pub fn LiveStreamCard(event: NostrEvent) -> Element {
    let visibility = crate::stores::social::content_policy::use_event_visibility(event.clone());
    let mut inline_playing = use_signal(|| false);
    let mut menu_open = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let toast = consume_toast();

    // O(1) reactive live revision from event_cache::ADDRESSABLES so viewer counts
    // and live -> ended transitions update automatically in place.
    let d_tag_initial = crate::utils::event::tag_value(&event, "d").unwrap_or_default();
    let coord_key = CoordinateKey::new(Kind::LiveEvent.as_u16(), event.pubkey, d_tag_initial);
    let active_event = event_cache::get_addressable(&coord_key)
        .filter(|cached| cached.event.created_at >= event.created_at)
        .map(|cached| (*cached.event).clone())
        .unwrap_or_else(|| event.clone());

    let parsed_meta = parse_live_stream(&active_event);
    let is_hidden = crate::stores::social::content_policy::is_hidden(&visibility.read());
    let now_secs = crate::platform::timestamp::now_secs();

    // Schedule background HLS liveness probe when live + unknown (proxy-safe, 5m cached).
    {
        let probe_url = if is_hidden {
            None
        } else {
            parsed_meta.as_ref().and_then(|meta| {
                let status: StreamStatus = meta.effective_status(now_secs).into();
                (status == StreamStatus::Live)
                    .then(|| meta.streaming_url.clone())
                    .flatten()
            })
        };
        use_effect(use_reactive(&probe_url, move |url_opt| {
            if let Some(url) = url_opt {
                live_store::schedule_liveness_probe(url);
            }
        }));
    }

    let author_pubkey = if is_hidden {
        String::new()
    } else {
        parsed_meta
            .as_ref()
            .map(|meta| meta.primary_author_pubkey().to_string())
            .unwrap_or_default()
    };
    let author_metadata = use_author_metadata(author_pubkey.clone());

    let Some(meta) = parsed_meta else {
        return rsx! { div { class: "hidden" } };
    };

    if is_hidden {
        return rsx! {};
    }

    let effective_status: StreamStatus = meta.effective_status(now_secs).into();
    let liveness = meta
        .streaming_url
        .as_deref()
        .map(live_store::get_liveness_tracked)
        .unwrap_or(StreamLivenessVerdict::Unknown);

    let is_confirmed_offline =
        effective_status == StreamStatus::Live && liveness == StreamLivenessVerdict::Offline;
    let author_name = author_metadata
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
    let author_picture = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.as_ref().map(|u| u.to_string()));
    let author_banner = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.banner.as_ref().map(|u| u.to_string()))
        .filter(|u| is_valid_http_url(u));

    let cover_url = meta
        .image
        .as_deref()
        .filter(|u| is_valid_http_url(u))
        .map(str::to_string)
        .or(author_banner);

    let naddr = meta.naddr();
    let naddr_for_copy = naddr.clone();
    let naddr_for_mini = naddr.clone();
    let subtitle_text = format_stream_subtitle(&meta, effective_status, is_confirmed_offline, now_secs);

    let playable_url: Option<(String, bool)> = match effective_status {
        StreamStatus::Live if !is_confirmed_offline => {
            meta.streaming_url.clone().map(|u| (u, false))
        }
        StreamStatus::Ended => meta.recording_url.clone().map(|u| (u, true)),
        _ => None,
    };

    let can_inline_play = playable_url.is_some();
    let has_shop = !meta.product_coords.is_empty();
    let has_goal = meta.goal_event_id.is_some();
    let notable_participants: Vec<_> = meta
        .participants
        .iter()
        .filter(|p| {
            !p.pubkey.eq_ignore_ascii_case(&author_pubkey)
                && matches!(
                    p.role,
                    LiveParticipantRole::Host
                        | LiveParticipantRole::Speaker
                        | LiveParticipantRole::Moderator
                )
        })
        .take(4)
        .cloned()
        .collect();

    let title_for_mini = meta.title.clone().unwrap_or_else(|| "Live Stream".to_string());
    let coord_for_mini = meta.coordinate.clone();
    let host_name_for_mini = author_name.clone();
    let host_pk_for_mini = author_pubkey.clone();
    let host_pic_for_mini = author_picture.clone();
    let poster_for_mini = cover_url.clone();
    let playable_for_mini = playable_url.clone();

    rsx! {
        div {
            class: "bg-card border border-border rounded-xl overflow-hidden shadow-xs hover:border-primary/40 transition",
            "data-card-root": "true",
            // Header row: AuthorHeader + status pill + 3-dot ActionMenu
            div { class: "px-4 py-3 flex items-center justify-between gap-2",
                div { class: "min-w-0 flex-1",
                    AuthorHeader {
                        pubkey: author_pubkey.clone(),
                        name: author_name.clone(),
                        picture: author_picture.clone(),
                        avatar_class: "w-10 h-10 rounded-full".to_string(),
                        subtitle: Some(rsx! {
                            div { class: "text-xs text-muted-foreground flex items-center gap-1.5 truncate",
                                if meta.host_verified {
                                    span {
                                        class: "text-emerald-500 inline-flex items-center shrink-0",
                                        title: "Verified NIP-53 Host",
                                        CheckCircleSolidIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                                span { class: "truncate", "{subtitle_text}" }
                            }
                        }),
                        div { class: "flex items-center gap-1.5 shrink-0",
                            if effective_status == StreamStatus::Live && !is_confirmed_offline {
                                span { class: "px-2 py-0.5 rounded-full bg-red-600 text-white text-[11px] font-bold flex items-center gap-1",
                                    span { class: "w-1.5 h-1.5 rounded-full bg-white animate-pulse" }
                                    "LIVE"
                                }
                            } else if is_confirmed_offline {
                                span { class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[11px] font-semibold",
                                    "OFFLINE"
                                }
                            } else if effective_status == StreamStatus::Planned {
                                span { class: "px-2 py-0.5 rounded-full bg-blue-600 text-white text-[11px] font-bold",
                                    "UPCOMING"
                                }
                            } else if meta.has_replay() {
                                span { class: "px-2 py-0.5 rounded-full bg-emerald-600/90 text-white text-[11px] font-bold",
                                    "REPLAY"
                                }
                            } else {
                                span { class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[11px] font-semibold",
                                    "ENDED"
                                }
                            }
                        }
                    }
                }
                div {
                    class: "relative shrink-0",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    ActionMenuTrigger {
                        label: "Stream actions".to_string(),
                        is_open: menu_open,
                    }
                    if *menu_open.read() {
                        ActionMenuPanel {
                            label: "Stream actions".to_string(),
                            is_open: menu_open,
                            Link {
                                to: crate::route_paths::address(&(naddr.clone())),
                                class: MENU_ITEM_CLASS,
                                onclick: move |_| menu_open.set(false),
                                "Open Stream & Chat"
                            }
                            if meta.content_warning.is_none()
                                && let Some((ref url, is_replay)) = playable_for_mini
                            {
                                {
                                    let url = url.clone();
                                    let naddr_mini = naddr_for_mini.clone();
                                    let coord_mini = coord_for_mini.clone();
                                    let title_mini = title_for_mini.clone();
                                    let host_name_mini = host_name_for_mini.clone();
                                    let host_pk_mini = host_pk_for_mini.clone();
                                    let host_pic_mini = host_pic_for_mini.clone();
                                    let poster_mini = poster_for_mini.clone();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: MENU_ITEM_CLASS,
                                            onclick: move |_| {
                                                menu_open.set(false);
                                                live_store::open_mini_player(
                                                    naddr_mini.clone(),
                                                    coord_mini.clone(),
                                                    title_mini.clone(),
                                                    host_name_mini.clone(),
                                                    host_pk_mini.clone(),
                                                    host_pic_mini.clone(),
                                                    url.clone(),
                                                    poster_mini.clone(),
                                                    is_replay,
                                                );
                                            },
                                            "Pop Out Mini-Player"
                                        }
                                    }
                                }
                            }
                            button {
                                r#type: "button",
                                class: MENU_ITEM_CLASS,
                                onclick: move |_| {
                                    menu_open.set(false);
                                    let addr = naddr_for_copy.clone();
                                    spawn(async move {
                                        if crate::platform::clipboard::copy_to_clipboard(&addr).await.is_ok() {
                                            toast.info(
                                                "Stream address copied".to_string(),
                                                ToastOptions::new(),
                                            );
                                        }
                                    });
                                },
                                "Copy Stream Address"
                            }
                            button {
                                r#type: "button",
                                class: MENU_ITEM_CLASS,
                                onclick: move |_| {
                                    menu_open.set(false);
                                    show_share_modal.set(true);
                                },
                                "Share Stream"
                            }
                        }
                    }
                }
            }

            // Media / Interactive Inline Player (wrapped in NIP-36 SensitiveGuard)
            SensitiveGuard {
                reason: meta.content_warning.as_deref().map(|r| {
                    let trimmed = r.trim();
                    if trimmed.is_empty() {
                        "Sensitive Content".to_string()
                    } else {
                        trimmed.to_string()
                    }
                }).map(Some),
                if *inline_playing.read()
                    && let Some((ref play_url, is_replay)) = playable_url
                {
                    div {
                        class: "relative bg-black",
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        LiveStreamPlayer {
                            stream_url: play_url.clone(),
                            poster: cover_url.clone(),
                            autoplay: true,
                            is_live: !is_replay,
                        }
                        div { class: "px-3 py-2 bg-muted/60 border-t border-border flex items-center justify-between text-xs",
                            button {
                                r#type: "button",
                                class: "text-muted-foreground hover:text-foreground transition",
                                onclick: move |_| inline_playing.set(false),
                                "Close preview"
                            }
                            Link {
                                to: crate::route_paths::address(&(naddr.clone())),
                                class: "font-semibold text-primary hover:underline",
                                if is_replay { "Open Full Replay →" } else { "Watch with Live Chat →" }
                            }
                        }
                    }
                } else {
                    div { class: "relative bg-black group",
                        Link {
                            to: crate::route_paths::address(&(naddr.clone())),
                            class: "block",
                            if let Some(ref img_url) = cover_url {
                                img {
                                    src: "{img_url}",
                                    class: "w-full aspect-video object-cover group-hover:opacity-90 transition",
                                    alt: "{meta.title.as_deref().unwrap_or(\"Live Stream thumbnail\")}",
                                    loading: "lazy",
                                }
                            } else {
                                div { class: "w-full aspect-video bg-gradient-to-br from-slate-900 via-zinc-900 to-slate-800 flex items-center justify-center",
                                    VideoCameraAlt2Icon { class: "w-20 h-20 text-zinc-600".to_string() }
                                }
                            }
                        }

                        // Center click-to-play CTA for live streams & VOD replays
                        if can_inline_play {
                            button {
                                r#type: "button",
                                class: "absolute inset-0 m-auto w-fit h-fit px-4 py-2.5 rounded-full bg-black/75 hover:bg-black/90 text-white font-semibold text-sm flex items-center gap-2 shadow-lg backdrop-blur-xs transition group-hover:scale-105 cursor-pointer",
                                aria_label: if effective_status == StreamStatus::Ended { "Play recording inline" } else { "Play live stream inline" },
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    e.prevent_default();
                                    inline_playing.set(true);
                                },
                                PlaySolidIcon { class: "w-4 h-4".to_string() }
                                if effective_status == StreamStatus::Ended {
                                    "Watch Recording"
                                } else {
                                    "Watch Preview"
                                }
                            }
                        }

                        // Bottom overlays: viewer count + feature badges
                        div { class: "absolute bottom-2 left-2 right-2 flex items-center justify-between gap-2 pointer-events-none",
                            div { class: "flex items-center gap-1.5",
                                if has_goal {
                                    span { class: "bg-amber-500/90 text-black text-[11px] font-bold px-2 py-0.5 rounded",
                                        "⚡ Goal"
                                    }
                                }
                                if has_shop {
                                    span { class: "bg-primary/90 text-primary-foreground text-[11px] font-bold px-2 py-0.5 rounded",
                                        "🛍 Live Shop"
                                    }
                                }
                            }
                            if effective_status == StreamStatus::Live && !is_confirmed_offline {
                                if let Some(viewers) = meta.current_participants {
                                    div { class: "bg-black/80 text-white text-xs font-medium px-2 py-0.5 rounded flex items-center gap-1 backdrop-blur-xs",
                                        MiniStreamCardIcon { class: "w-3 h-3".to_string() }
                                        "{viewers}"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Body: title, summary, speakers/mods, hashtags, and Watch CTA
            div { class: "p-4 space-y-2.5",
                Link {
                    to: crate::route_paths::address(&(naddr.clone())),
                    class: "block group",
                    h3 { class: "font-bold text-base sm:text-lg leading-snug group-hover:text-primary transition line-clamp-2",
                        "{meta.title.as_deref().unwrap_or(\"Untitled Live Stream\")}"
                    }
                }
                if let Some(ref summary_text) = meta.summary
                    && !summary_text.is_empty()
                {
                    p { class: "text-sm text-muted-foreground whitespace-pre-wrap line-clamp-2",
                        "{summary_text}"
                    }
                }
                if !notable_participants.is_empty() {
                    div { class: "flex flex-wrap items-center gap-2 pt-0.5",
                        for participant in notable_participants.iter() {
                            StreamParticipantChip {
                                key: "{participant.pubkey}",
                                pubkey: participant.pubkey.clone(),
                                role_label: participant.role.label().to_string(),
                            }
                        }
                    }
                }
                div { class: "flex items-center justify-between gap-2 pt-1",
                    if !meta.tags.is_empty() {
                        div { class: "flex flex-wrap gap-1.5 min-w-0",
                            for tag in meta.tags.iter().take(4) {
                                Link {
                                    key: "{tag}",
                                    to: crate::route_paths::videos_live_tag(&(tag.clone())),
                                    class: "text-xs bg-accent hover:bg-accent/80 text-primary px-2 py-0.5 rounded-full transition",
                                    onclick: move |e: Event<MouseData>| e.stop_propagation(),
                                    "#{tag}"
                                }
                            }
                        }
                    } else {
                        div {}
                    }
                        Link {
                            to: crate::route_paths::address(&(naddr.clone())),
                            class: "shrink-0 inline-flex items-center gap-1.5 text-xs font-semibold text-primary hover:underline",
                            onclick: move |e: Event<MouseData>| e.stop_propagation(),
                            if effective_status == StreamStatus::Live {
                            "Join Stream →"
                        } else if meta.has_replay() {
                            "Open Replay →"
                        } else {
                            "View Details →"
                        }
                    }
                }
            }

            if *show_share_modal.read() {
                ShareModal {
                    target: ShareTarget::event(&active_event.clone(), None),
                    on_close: move |_| show_share_modal.set(false),
                }
            }
        }
    }
}

#[component]
fn StreamParticipantChip(pubkey: String, role_label: String) -> Element {
    let meta = use_author_metadata(pubkey.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&pubkey));
    let pic = meta
        .read()
        .as_ref()
        .and_then(|m| m.picture.as_ref().map(|u| u.to_string()));
    rsx! {
        Link {
            to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(&pubkey))),
            onclick: move |e: MouseEvent| e.stop_propagation(),
            class: "inline-flex items-center gap-1.5 px-2 py-0.5 rounded-full bg-muted/70 hover:bg-accent text-xs transition",
            UserAvatar {
                picture: pic,
                name: name.clone(),
                class: "w-4 h-4 rounded-full".to_string(),
                disc_class: "bg-primary/20 text-primary text-[9px] font-bold".to_string(),
            }
            span { class: "font-medium max-w-[110px] truncate", "{name}" }
            span { class: "text-[10px] text-muted-foreground", "{role_label}" }
        }
    }
}
