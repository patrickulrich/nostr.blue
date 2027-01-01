//! Compact grid card (`MiniLiveStreamCard`) for `/videos/live`, `/videos/live/tag/:tag`,
//! and the `/videos` Live Now shelf.
//!
//! Powered by the canonical `ParsedLiveStream` parser, O(1) reactive `event_cache::ADDRESSABLES`,
//! and `live_store::STREAM_LIVENESS`, with `UserAvatar`, `SensitiveGuard`, tags, uptime/countdown,
//! replay badges, participant/friend avatars, and a 3-dot quick-action menu.

use crate::components::icons::{
    CheckCircleSolidIcon, FlagIcon, MiniStreamCardIcon, ShoppingBagIcon, VideoCameraAlt2Icon,
    ZapIcon,
};
use crate::components::live::stream_card::format_stream_duration;
use crate::components::{
    NoteFollowReportBanner, ReportModal, SensitiveGuard, ShareModal, ShareTarget, StreamStatus,
    UserAvatar, WotAuthorCue,
};
use crate::hooks::use_author_metadata;
use crate::stores::event_cache::{self, CoordinateKey};
use crate::stores::live_store;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::profiles;
use crate::utils::time::format_time_ago;
use crate::utils::truncate_pubkey;
use crate::utils::validation::is_valid_http_url;
use dioxus::events::MouseData;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::{Event as NostrEvent, Kind};
use nostrblue_protocol::nips::nip53::{parse_live_stream, StreamLivenessVerdict};
use nostrblue_ui::{ActionMenuPanel, ActionMenuTrigger, MENU_ITEM_CLASS};

#[component]
pub fn MiniLiveStreamCard(
    event: NostrEvent,
    #[props(default)] friends_watching: Vec<String>,
    #[props(default = false)] show_wot_cue: bool,
) -> Element {
    let visibility = crate::stores::social::content_policy::use_event_visibility(event.clone());
    let mut menu_open = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut show_report_modal = use_signal(|| false);
    let has_signer = *HAS_SIGNER.read();
    let toast = consume_toast();

    let d_tag_initial = crate::utils::event::tag_value(&event, "d").unwrap_or_default();
    let coord_key = CoordinateKey::new(Kind::LiveEvent.as_u16(), event.pubkey, d_tag_initial);
    let active_event = event_cache::get_addressable(&coord_key)
        .filter(|cached| cached.event.created_at >= event.created_at)
        .map(|cached| (*cached.event).clone())
        .unwrap_or_else(|| event.clone());

    let parsed_meta = parse_live_stream(&active_event);
    let is_hidden = crate::stores::social::content_policy::is_hidden(&visibility.read());
    let now_secs = crate::platform::timestamp::now_secs();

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
    let display_name = author_metadata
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

    let live_uptime = if effective_status == StreamStatus::Live && !is_confirmed_offline {
        meta.starts
            .filter(|&s| s > 0 && now_secs >= s)
            .map(|s| format_stream_duration(now_secs - s))
    } else {
        None
    };

    let planned_countdown = if effective_status == StreamStatus::Planned {
        meta.starts
            .filter(|&s| s > now_secs)
            .map(|s| format!("In {}", format_stream_duration(s - now_secs)))
    } else {
        None
    };

    let mini_playable: Option<(String, bool)> = match effective_status {
        StreamStatus::Live if !is_confirmed_offline => {
            meta.streaming_url.clone().map(|u| (u, false))
        }
        StreamStatus::Ended => meta.recording_url.clone().map(|u| (u, true)),
        _ => None,
    };

    // Avatar stack: friends chatting/watching first, then co-hosts/speakers
    let mut stack_pubkeys: Vec<String> = friends_watching.into_iter().take(3).collect();
    if stack_pubkeys.len() < 3 {
        for p in &meta.participants {
            if !p.pubkey.eq_ignore_ascii_case(&author_pubkey)
                && !stack_pubkeys.iter().any(|k| k.eq_ignore_ascii_case(&p.pubkey))
            {
                stack_pubkeys.push(p.pubkey.clone());
                if stack_pubkeys.len() >= 3 {
                    break;
                }
            }
        }
    }

    let title_for_mini = meta.title.clone().unwrap_or_else(|| "Live Stream".to_string());
    let coord_for_mini = meta.coordinate.clone();
    let host_name_for_mini = display_name.clone();
    let host_pk_for_mini = author_pubkey.clone();
    let host_pic_for_mini = author_picture.clone();
    let poster_for_mini = cover_url.clone();

    rsx! {
        div {
            class: "group flex flex-col",
            "data-card-root": "true",
            // 16:9 Thumbnail inside SensitiveGuard
            div { class: "relative aspect-video bg-muted rounded-xl overflow-hidden mb-2.5 border border-border/60",
                SensitiveGuard {
                    reason: meta.content_warning.as_deref().map(|r| {
                        let trimmed = r.trim();
                        if trimmed.is_empty() {
                            "Sensitive Content".to_string()
                        } else {
                            trimmed.to_string()
                        }
                    }).map(Some),
                    Link {
                        to: crate::route_paths::address(&(naddr.clone())),
                        class: "block w-full h-full",
                        if let Some(ref img_url) = cover_url {
                            img {
                                src: "{img_url}",
                                alt: "{meta.title.as_deref().unwrap_or(\"Live Stream\")}",
                                class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-200",
                                loading: "lazy",
                            }
                        } else {
                            div { class: "w-full h-full flex items-center justify-center bg-gradient-to-br from-slate-900 via-zinc-900 to-slate-800",
                                VideoCameraAlt2Icon { class: "w-12 h-12 text-zinc-600".to_string() }
                            }
                        }

                        // Subtle bottom gradient for badge legibility
                        div { class: "absolute inset-x-0 bottom-0 h-14 bg-gradient-to-t from-black/70 via-black/25 to-transparent pointer-events-none" }

                        // Top-left status badge
                        if effective_status == StreamStatus::Live && !is_confirmed_offline {
                            div { class: "absolute top-2 left-2 bg-red-600 text-white text-[11px] font-bold px-2 py-0.5 rounded flex items-center gap-1.5 shadow",
                                span { class: "w-1.5 h-1.5 bg-white rounded-full animate-pulse" }
                                "LIVE"
                                if let Some(ref up) = live_uptime {
                                    span { class: "font-normal opacity-90", "· {up}" }
                                }
                            }
                        } else if is_confirmed_offline {
                            div { class: "absolute top-2 left-2 bg-black/75 text-zinc-200 text-[11px] font-semibold px-2 py-0.5 rounded",
                                "OFFLINE"
                            }
                        } else if effective_status == StreamStatus::Planned {
                            div { class: "absolute top-2 left-2 bg-blue-600 text-white text-[11px] font-bold px-2 py-0.5 rounded shadow",
                                if let Some(ref cd) = planned_countdown {
                                    "{cd}"
                                } else {
                                    "UPCOMING"
                                }
                            }
                        } else if meta.has_replay() {
                            div { class: "absolute top-2 left-2 bg-emerald-600/90 text-white text-[11px] font-bold px-2 py-0.5 rounded shadow",
                                "REPLAY"
                            }
                        } else {
                            div { class: "absolute top-2 left-2 bg-black/70 text-zinc-300 text-[11px] font-semibold px-2 py-0.5 rounded",
                                "ENDED"
                            }
                        }

                        // Top-right feature pills (Goal / Shop)
                        if meta.goal_event_id.is_some() || !meta.product_coords.is_empty() {
                            div { class: "absolute top-2 right-2 flex items-center gap-1",
                                if meta.goal_event_id.is_some() {
                                    span {
                                        class: "bg-amber-500/90 text-black p-1 rounded flex items-center justify-center shadow",
                                        title: "Active Zap Goal",
                                        ZapIcon { class: "w-3 h-3".to_string(), filled: true }
                                    }
                                }
                                if !meta.product_coords.is_empty() {
                                    span {
                                        class: "bg-primary/90 text-primary-foreground p-1 rounded flex items-center justify-center shadow",
                                        title: "Live Shop",
                                        ShoppingBagIcon { class: "w-3 h-3".to_string() }
                                    }
                                }
                            }
                        }

                        // Bottom-left stacked avatars (friends / speakers)
                        if !stack_pubkeys.is_empty() {
                            div { class: "absolute bottom-2 left-2 flex items-center -space-x-1.5",
                                for pk in stack_pubkeys.iter() {
                                    MiniStackAvatar { key: "{pk}", pubkey: pk.clone() }
                                }
                            }
                        }

                        // Bottom-right viewer count
                        if effective_status == StreamStatus::Live && !is_confirmed_offline {
                            if let Some(viewers) = meta.current_participants {
                                div { class: "absolute bottom-2 right-2 bg-black/80 text-white text-xs font-medium px-2 py-0.5 rounded flex items-center gap-1 backdrop-blur-xs",
                                    MiniStreamCardIcon { class: "w-3 h-3".to_string() }
                                    "{viewers}"
                                }
                            }
                        }
                    }
                }
            }

            NoteFollowReportBanner { event_id: active_event.id.to_hex() }

            // Metadata footer: avatar + title + host + tags + 3-dot menu
            div { class: "flex items-start gap-2.5",
                Link {
                    to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey))),
                    class: "shrink-0 mt-0.5",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    div {
                        class: if effective_status == StreamStatus::Live && !is_confirmed_offline {
                            "p-0.5 rounded-full ring-2 ring-red-500"
                        } else {
                            ""
                        },
                        UserAvatar {
                            picture: author_picture.clone(),
                            name: display_name.clone(),
                            class: "w-8 h-8 rounded-full".to_string(),
                        }
                    }
                }
                div { class: "flex-1 min-w-0",
                    Link {
                        to: crate::route_paths::address(&(naddr.clone())),
                        class: "block",
                        h3 { class: "font-semibold text-sm leading-snug line-clamp-2 mb-0.5 group-hover:text-primary transition",
                            "{meta.title.as_deref().unwrap_or(\"Untitled Live Stream\")}"
                        }
                    }
                    Link {
                        to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey))),
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        class: "text-xs text-muted-foreground hover:text-foreground transition flex items-center gap-1 truncate",
                        span { class: "truncate", "{display_name}" }
                        if meta.host_verified {
                            span {
                                class: "text-emerald-500 shrink-0",
                                title: "Verified host",
                                CheckCircleSolidIcon { class: "w-3 h-3".to_string() }
                            }
                        }
                        if show_wot_cue {
                            WotAuthorCue { author_pubkey: author_pubkey.clone() }
                        }
                    }
                    div { class: "flex items-center gap-1.5 mt-1 flex-wrap",
                        for tag in meta.tags.iter().take(2) {
                            Link {
                                key: "{tag}",
                                to: crate::route_paths::videos_live_tag(&(tag.clone())),
                                onclick: move |e: Event<MouseData>| e.stop_propagation(),
                                class: "text-[11px] bg-accent hover:bg-accent/80 text-muted-foreground hover:text-foreground px-1.5 py-0.5 rounded transition truncate max-w-[110px]",
                                "#{tag}"
                            }
                        }
                        if meta.tags.is_empty() {
                            span { class: "text-[11px] text-muted-foreground",
                                "{format_time_ago(active_event.created_at.as_secs())}"
                            }
                        }
                    }
                }
                div {
                    class: "relative shrink-0",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    ActionMenuTrigger {
                        label: "Stream options".to_string(),
                        is_open: menu_open,
                        icon_class: "w-4 h-4".to_string(),
                    }
                    if *menu_open.read() {
                        ActionMenuPanel {
                            label: "Stream options".to_string(),
                            is_open: menu_open,
                            if meta.content_warning.is_none()
                                && let Some((ref url, is_replay)) = mini_playable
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
                                "Copy Address"
                            }
                            button {
                                r#type: "button",
                                class: MENU_ITEM_CLASS,
                                onclick: move |_| {
                                    menu_open.set(false);
                                    show_share_modal.set(true);
                                },
                                "Share"
                            }
                            if has_signer {
                                button {
                                    r#type: "button",
                                    class: "{MENU_ITEM_CLASS} text-destructive",
                                    onclick: move |_| {
                                        menu_open.set(false);
                                        show_report_modal.set(true);
                                    },
                                    FlagIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { "Report Stream" }
                                }
                            }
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

            if *show_report_modal.read() {
                ReportModal {
                    event_id: active_event.id.to_hex(),
                    author_pubkey: author_pubkey.clone(),
                    on_close: move |_| show_report_modal.set(false),
                }
            }
        }
    }
}

#[component]
fn MiniStackAvatar(pubkey: String) -> Element {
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
        div { class: "rounded-full ring-2 ring-black/80 overflow-hidden",
            UserAvatar {
                picture: pic,
                name,
                class: "w-5 h-5 rounded-full".to_string(),
                disc_class: "bg-primary/80 text-primary-foreground text-[9px] font-bold".to_string(),
            }
        }
    }
}
