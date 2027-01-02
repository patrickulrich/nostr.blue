//! Grid card for a Blossom blob on `/blossom`.
//!
//! Uses `use_set_compare_equal` for O(1) active-inspector highlight and
//! `ResilientImage` with mirror failover.

use dioxus::prelude::*;
use dioxus_signals::SetCompare;

use crate::components::icons::{
    CheckIcon, ClockIcon, FileIcon, FilmIcon, LockIcon, MusicIcon,
};
use crate::components::ResilientImage;
use crate::stores::media::blossom_store::{
    self, BlobPresenceState, MediaItem,
};

#[component]
pub fn BlobCard(
    item: MediaItem,
    active_compare: SetCompare<Option<String>>,
    is_selected: bool,
    is_unused: bool,
    total_servers: usize,
    on_toggle_select: EventHandler<String>,
    on_inspect: EventHandler<MediaItem>,
) -> Element {
    let sha = item.sha256.clone();
    let is_active = use_set_compare_equal(Some(sha.clone()), active_compare);

    let is_image = item.mime_type.starts_with("image/");
    let is_hls = item.is_hls_playlist();
    let is_video = item.mime_type.starts_with("video/") || is_hls;
    let is_audio = item.mime_type.starts_with("audio/");
    let has_sunset = item.has_sunset();
    let present_count = item.present_server_count();
    let fully_mirrored = total_servers > 0 && present_count >= total_servers;
    let short_hash = &sha[..8.min(sha.len())];
    let size_label = blossom_store::format_bytes(item.size);
    let date_label = crate::utils::format_relative_time_or(item.uploaded, "recently");

    let border_cls = if *is_active.read() {
        "border-2 border-primary ring-2 ring-primary/25"
    } else if is_selected {
        "border-2 border-blue-500"
    } else {
        "border border-border hover:border-primary/50"
    };

    let sha_select = sha.clone();
    let item_inspect = item.clone();

    rsx! {
        div {
            class: "group relative rounded-xl overflow-hidden bg-card transition cursor-pointer flex flex-col {border_cls}",
            onclick: move |_| on_inspect.call(item_inspect.clone()),

            // Media thumbnail viewport
            div { class: "relative aspect-square bg-muted/60 overflow-hidden",
                if item.is_encrypted {
                    div { class: "w-full h-full flex flex-col items-center justify-center gap-1.5 bg-muted/80 text-muted-foreground p-3",
                        LockIcon { class: "w-8 h-8 text-amber-500".to_string() }
                        span { class: "text-[11px] font-semibold text-foreground", "Encrypted" }
                        span { class: "text-[10px] font-mono truncate max-w-full", "{short_hash}" }
                    }
                } else if is_image {
                    ResilientImage {
                        url: item.url.clone(),
                        alt: format!("Blossom image {short_hash}"),
                        class: "w-full h-full object-cover group-hover:scale-[1.02] transition-transform duration-200".to_string(),
                        container_class: "w-full h-full".to_string(),
                        fallbacks: item.mirrors.clone(),
                        sha256: Some(item.sha256.clone()),
                        reserve_aspect: false,
                    }
                } else if is_video {
                    div { class: "w-full h-full flex flex-col items-center justify-center gap-1.5 bg-zinc-900/90 text-white/80 p-3",
                        FilmIcon { class: "w-9 h-9 text-white/75".to_string() }
                        span { class: "px-2 py-0.5 rounded-full bg-white/15 text-[10px] font-semibold uppercase tracking-wide",
                            if is_hls {
                                "HLS · {item.hls_segments.len()} seg"
                            } else {
                                "Video"
                            }
                        }
                    }
                } else if is_audio {
                    div { class: "w-full h-full flex flex-col items-center justify-center gap-1.5 bg-muted/80 text-muted-foreground p-3",
                        MusicIcon { class: "w-9 h-9 text-primary/80".to_string() }
                        span { class: "text-[10px] font-mono truncate max-w-full", "{item.mime_type}" }
                    }
                } else {
                    div { class: "w-full h-full flex flex-col items-center justify-center gap-1.5 bg-muted/70 text-muted-foreground p-3",
                        FileIcon { class: "w-9 h-9".to_string() }
                        span { class: "text-[10px] font-mono truncate max-w-full", "{item.mime_type}" }
                    }
                }

                // Multi-select checkbox (top-left)
                button {
                    r#type: "button",
                    aria_label: if is_selected { "Deselect file" } else { "Select file" },
                    class: if is_selected {
                        "absolute top-2 left-2 w-6 h-6 rounded-md bg-blue-500 text-white flex items-center justify-center shadow cursor-pointer"
                    } else {
                        "absolute top-2 left-2 w-6 h-6 rounded-md border-2 border-white/85 bg-black/35 group-hover:bg-black/55 text-white flex items-center justify-center transition cursor-pointer"
                    },
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        on_toggle_select.call(sha_select.clone());
                    },
                    if is_selected {
                        CheckIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }

                // Top-right status badges: replication count + Sunset + Encrypted
                div { class: "absolute top-2 right-2 flex items-center gap-1",
                    if has_sunset {
                        span {
                            title: item.earliest_sunset().unwrap_or("Expiring soon (BUD-01 Sunset)"),
                            class: "inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded-full bg-amber-500 text-white text-[10px] font-semibold shadow",
                            ClockIcon { class: "w-3 h-3".to_string() }
                            "Exp"
                        }
                    }
                    if total_servers > 1 {
                        span {
                            title: format!("Stored on {present_count} of {total_servers} configured servers"),
                            class: if fully_mirrored {
                                "px-1.5 py-0.5 rounded-full bg-emerald-600/90 text-white text-[10px] font-semibold shadow"
                            } else {
                                "px-1.5 py-0.5 rounded-full bg-amber-600/90 text-white text-[10px] font-semibold shadow"
                            },
                            "{present_count}/{total_servers}"
                        }
                    }
                }

                // Bottom gradient info overlay
                div { class: "absolute inset-x-0 bottom-0 px-2.5 py-1.5 bg-gradient-to-t from-black/75 via-black/35 to-transparent text-white flex items-center justify-between gap-1 text-[11px]",
                    span { class: "font-medium truncate", "{size_label}" }
                    span { class: "text-white/80 text-[10px] shrink-0", "{date_label}" }
                }
            }

            // Compact footer strip: per-server presence dots + unused/hash cue
            div { class: "px-2.5 py-1.5 flex items-center justify-between gap-1.5 bg-card border-t border-border/60 text-[10px] text-muted-foreground",
                span { class: "font-mono truncate", "{short_hash}" }
                div { class: "flex items-center gap-1 shrink-0",
                    if is_unused && !item.is_encrypted {
                        span {
                            title: "Not referenced in your local Nostr posts",
                            class: "px-1.5 py-0.2 rounded bg-muted text-muted-foreground text-[9px] font-medium",
                            "Unused"
                        }
                    }
                    if !item.presence.is_empty() {
                        div { class: "flex items-center gap-0.5",
                            for p in item.presence.iter().take(5) {
                                {
                                    let (dot_cls, tip) = match &p.state {
                                        BlobPresenceState::Present { sunset: Some(s) } => (
                                            "bg-amber-500",
                                            format!("{}: present (Sunset: {s})", p.server),
                                        ),
                                        BlobPresenceState::Present { sunset: None } => (
                                            "bg-emerald-500",
                                            format!("{}: present", p.server),
                                        ),
                                        BlobPresenceState::Missing => (
                                            "bg-muted-foreground/30",
                                            format!("{}: missing", p.server),
                                        ),
                                        BlobPresenceState::Pending => (
                                            "bg-sky-500/50 animate-pulse",
                                            format!("{}: syncing", p.server),
                                        ),
                                        BlobPresenceState::Failed(reason) => (
                                            "bg-red-500/70",
                                            format!("{}: {reason}", p.server),
                                        ),
                                    };
                                    rsx! {
                                        span {
                                            key: "{p.server}",
                                            title: "{tip}",
                                            class: "w-1.5 h-1.5 rounded-full {dot_cls}",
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
