//! Bottom-left creator attribution, repost pill, series chip, audio pill,
//! collaborator avatars, WoT cues, caption, and hashtags for `/videos/verts`.
//!
//! Only tight inline interactive children carry `pointer-events-auto` and
//! `stop_propagation` so empty stage area beside short titles remains responsive
//! to double-tap-to-like and hold-to-peek gestures.

use crate::components::icons::{CheckIcon, FilmIcon, MusicIcon, PlusIcon, Repeat2Icon};
use crate::components::{NoteFollowReportBanner, UserAvatar, WotAuthorCue};
use crate::hooks::use_author_metadata;
use crate::stores::nostr_client;
use crate::utils::format::{format_relative_time_or, truncate_pubkey};
use crate::utils::nips::nip19_urls::profile_route_id;
use crate::utils::video_kinds::{ParsedVideo, VideoAudioRef, VideoCreditTarget};
use dioxus::prelude::*;
use std::rc::Rc;

#[derive(Props, Clone, PartialEq)]
pub(crate) struct VertsMetadataOverlayProps {
    pub active_event_id_hex: String,
    pub active_author_pk: String,
    pub display_name: String,
    pub author_picture: Option<String>,
    pub reposter_pubkey: Option<String>,
    pub parsed: Rc<ParsedVideo>,
    pub is_open_source: bool,
    pub is_own_short: bool,
    pub show_follow_badge: bool,
    pub just_followed: bool,
    pub follow_disabled: bool,
    pub on_follow: EventHandler<()>,
    pub on_open_creator: EventHandler<()>,
    pub on_select_hashtag: EventHandler<String>,
    pub on_open_series: EventHandler<String>,
    pub on_select_audio_ref: EventHandler<VideoAudioRef>,
    pub on_open_details: EventHandler<()>,
}

#[component]
pub(crate) fn VertsMetadataOverlay(props: VertsMetadataOverlayProps) -> Element {
    let parsed = props.parsed.clone();
    let author_route = crate::route_paths::address(&(profile_route_id(&props.active_author_pk)));
    let reposter_pk = props.reposter_pubkey.clone().unwrap_or_default();
    let reposter_meta = use_author_metadata(reposter_pk.clone());
    let reposter_name = if reposter_pk.is_empty() {
        String::new()
    } else {
        reposter_meta
            .read()
            .as_ref()
            .and_then(crate::stores::profiles::display_name_or_name)
            .unwrap_or_else(|| truncate_pubkey(&reposter_pk))
    };

    // Lazily resolve dedicated `["e", id, relay, "audio"]` title when present.
    let audio_ref = parsed.audio_ref.clone();
    let mut audio_label: Signal<Option<String>> = use_signal(|| None);
    use_effect(use_reactive(&audio_ref, move |aref| {
        audio_label.set(None);
        let Some(r) = aref else {
            return;
        };
        let id = r.event_id.clone();
        spawn(async move {
            if let Ok(Some(located)) =
                nostr_client::fetch_event_by_id(&id, nostr_client::FetchProfile::Fast).await
            {
                let title = located
                    .event
                    .tags
                    .iter()
                    .find(|t| matches!(t.kind(), "title" | "subject"))
                    .and_then(|t| t.content())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .or_else(|| {
                        let c = located.event.content.trim();
                        (!c.is_empty()).then(|| c.chars().take(48).collect())
                    })
                    .unwrap_or_else(|| "Original Sound".to_string());
                audio_label.set(Some(title));
            }
        });
    }));

    let collaborator_pks: Vec<String> = parsed
        .credits
        .iter()
        .filter_map(|c| match &c.target {
            VideoCreditTarget::Person { pubkey_hex }
                if c.label.eq_ignore_ascii_case("collaborator")
                    || c.label.eq_ignore_ascii_case("featuring") =>
            {
                Some(pubkey_hex.clone())
            }
            _ => None,
        })
        .take(3)
        .collect();

    let loops_label = parsed.original_loops.map(|n| {
        if n >= 1_000_000 {
            format!("{:.1}M loops", n as f64 / 1_000_000.0)
        } else if n >= 1_000 {
            format!("{:.1}k loops", n as f64 / 1_000.0)
        } else {
            format!("{n} loops")
        }
    });

    rsx! {
        div { class: "min-w-0 flex-1 space-y-2 pointer-events-none",
            // Follow-report safety warning banner (when direct follows reported this event)
            div {
                class: "w-fit max-w-full pointer-events-auto",
                "data-verts-no-swipe": "",
                onclick: move |e| e.stop_propagation(),
                NoteFollowReportBanner { event_id: props.active_event_id_hex.clone() }
            }

            // Repost attribution pill (Following `kind 16` reposts)
            if !reposter_pk.is_empty() {
                Link {
                    to: crate::route_paths::address(&(profile_route_id(&reposter_pk))),
                    class: "inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full bg-black/50 hover:bg-black/70 border border-white/15 text-[11px] font-medium text-white/90 backdrop-blur-md w-fit max-w-full pointer-events-auto transition",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    Repeat2Icon { class: "w-3 h-3 text-emerald-400 shrink-0".to_string() }
                    span { class: "truncate", "Reposted by {reposter_name}" }
                }
            }

            // Series chip (NIP-51 Kind 30005 series coordinate)
            if let Some(ref series_coord) = parsed.series_coordinate {
                {
                    let coord = series_coord.clone();
                    let label = coord
                        .splitn(3, ':')
                        .nth(2)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Series")
                        .replace(['-', '_'], " ");
                    rsx! {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full bg-primary/25 hover:bg-primary/40 border border-primary/40 text-[11px] font-semibold text-white backdrop-blur-md w-fit max-w-full pointer-events-auto transition cursor-pointer",
                            "data-verts-no-swipe": "",
                            onclick: move |e| {
                                e.stop_propagation();
                                props.on_open_series.call(coord.clone());
                            },
                            FilmIcon { class: "w-3 h-3 shrink-0".to_string() }
                            span { class: "truncate", "Series · {label}" }
                        }
                    }
                }
            }

            // Creator row: avatar with corner `+` Follow badge + hug-text name + WoT cue + collaborators
            div {
                class: "flex items-center gap-2.5 w-fit max-w-full pointer-events-auto",
                "data-verts-no-swipe": "",
                onclick: move |e| e.stop_propagation(),
                div { class: "relative shrink-0",
                    // Desktop opens in-place Creator tab; mobile navigates to profile
                    button {
                        r#type: "button",
                        class: "hidden lg:block rounded-full cursor-pointer",
                        aria_label: "Open creator panel",
                        onclick: move |_| props.on_open_creator.call(()),
                        UserAvatar {
                            picture: props.author_picture.clone(),
                            name: props.display_name.clone(),
                            class: "w-10 h-10 rounded-full ring-2 ring-white/85".to_string(),
                            author_pubkey: Some(props.active_author_pk.clone()),
                        }
                    }
                    Link {
                        to: author_route.clone(),
                        class: "block lg:hidden rounded-full",
                        UserAvatar {
                            picture: props.author_picture.clone(),
                            name: props.display_name.clone(),
                            class: "w-10 h-10 rounded-full ring-2 ring-white/85".to_string(),
                            author_pubkey: Some(props.active_author_pk.clone()),
                        }
                    }
                    // Compact avatar-corner `+` Follow badge (44x44 accessible tap area centered on corner)
                    if props.show_follow_badge || props.just_followed {
                        button {
                            r#type: "button",
                            disabled: props.follow_disabled || props.just_followed,
                            aria_label: if props.just_followed { "Following creator" } else { "Follow creator" },
                            class: "absolute -bottom-2 -right-2 w-8 h-8 flex items-center justify-center cursor-pointer",
                            onclick: move |e| {
                                e.stop_propagation();
                                if !props.just_followed {
                                    props.on_follow.call(());
                                }
                            },
                            span {
                                class: if props.just_followed {
                                    "w-5 h-5 rounded-full bg-emerald-500 text-white ring-2 ring-black flex items-center justify-center shadow-md transition-colors duration-200"
                                } else {
                                    "w-5 h-5 rounded-full bg-primary hover:bg-primary/90 text-primary-foreground ring-2 ring-black flex items-center justify-center shadow-md transition-colors duration-200"
                                },
                                if props.just_followed {
                                    CheckIcon { class: "w-3 h-3".to_string() }
                                } else {
                                    PlusIcon { class: "w-3 h-3".to_string() }
                                }
                            }
                        }
                    }
                }

                div { class: "min-w-0",
                    div { class: "flex items-center gap-1.5 min-w-0",
                        button {
                            r#type: "button",
                            class: "hidden lg:inline font-semibold text-sm text-white hover:underline truncate drop-shadow cursor-pointer",
                            onclick: move |_| props.on_open_creator.call(()),
                            "{props.display_name}"
                        }
                        Link {
                            to: author_route,
                            class: "inline lg:hidden font-semibold text-sm text-white truncate drop-shadow",
                            "{props.display_name}"
                        }
                        if props.is_open_source && !props.is_own_short {
                            WotAuthorCue { author_pubkey: props.active_author_pk.clone() }
                        }
                    }
                    div { class: "flex items-center gap-1.5 text-[11px] text-white/70 drop-shadow",
                        span { {format_relative_time_or(parsed.published_at, "just now")} }
                        if let Some(ref loops_txt) = loops_label {
                            span { "· {loops_txt}" }
                        }
                    }
                }

                if !collaborator_pks.is_empty() {
                    div { class: "flex items-center -space-x-1.5 pl-1",
                        for pk in collaborator_pks {
                            VertsMiniCollabAvatar { key: "collab-{pk}", pubkey_hex: pk }
                        }
                    }
                }
            }

            if let Some(ref title) = parsed.title {
                button {
                    r#type: "button",
                    class: "block text-left w-fit max-w-full pointer-events-auto cursor-pointer",
                    "data-verts-no-swipe": "",
                    onclick: move |e| {
                        e.stop_propagation();
                        props.on_open_details.call(());
                    },
                    h2 { class: "text-sm sm:text-base font-semibold text-white line-clamp-2 drop-shadow",
                        "{title}"
                    }
                }
            }
            if !parsed.description.trim().is_empty() {
                button {
                    r#type: "button",
                    class: "block text-left w-fit max-w-full pointer-events-auto cursor-pointer",
                    "data-verts-no-swipe": "",
                    onclick: move |e| {
                        e.stop_propagation();
                        props.on_open_details.call(());
                    },
                    p { class: "text-xs sm:text-sm text-white/85 line-clamp-2 drop-shadow",
                        "{parsed.description}"
                    }
                }
            }

            // Dedicated NIP-71 audio attribution pill (`♪ Sound Title`)
            if let Some(ref aref) = parsed.audio_ref {
                {
                    let aref_clone = aref.clone();
                    let sound_text = audio_label
                        .read()
                        .clone()
                        .unwrap_or_else(|| "Original Sound".to_string());
                    rsx! {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-black/45 hover:bg-black/65 border border-white/15 text-xs font-medium text-white/95 backdrop-blur-md w-fit max-w-full pointer-events-auto transition cursor-pointer",
                            "data-verts-no-swipe": "",
                            onclick: move |e| {
                                e.stop_propagation();
                                props.on_select_audio_ref.call(aref_clone.clone());
                            },
                            MusicIcon { class: "w-3.5 h-3.5 text-primary shrink-0".to_string() }
                            span { class: "truncate max-w-[200px]", "{sound_text}" }
                        }
                    }
                }
            }

            if !parsed.hashtags.is_empty() {
                div {
                    class: "flex flex-wrap gap-1.5 pt-0.5 w-fit max-w-full pointer-events-auto",
                    "data-verts-no-swipe": "",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    for tag in parsed.hashtags.iter().take(4) {
                        {
                            let tag_clone = tag.clone();
                            rsx! {
                                button {
                                    key: "ht-{tag}",
                                    r#type: "button",
                                    class: "text-xs font-medium text-white/90 hover:text-primary bg-white/10 hover:bg-white/20 px-2 py-0.5 rounded-full backdrop-blur-xs transition cursor-pointer",
                                    onclick: move |_| props.on_select_hashtag.call(tag_clone.clone()),
                                    "#{tag}"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn VertsMiniCollabAvatar(pubkey_hex: String) -> Element {
    let meta = use_author_metadata(pubkey_hex.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&pubkey_hex));
    let pic = meta.read().as_ref().and_then(|m| m.picture.clone());
    rsx! {
        Link {
            to: crate::route_paths::address(&(profile_route_id(&pubkey_hex))),
            title: "Collaborator: {name}",
            class: "rounded-full ring-1 ring-black",
            UserAvatar {
                picture: pic,
                name,
                class: "w-5 h-5 rounded-full".to_string(),
                author_pubkey: Some(pubkey_hex),
            }
        }
    }
}
