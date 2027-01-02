//! Dense file-manager table view for `/blossom`.

use std::collections::{HashMap, HashSet};

use dioxus::prelude::*;

use crate::components::icons::{
    CheckIcon, ClockIcon, CopyIcon, FileIcon, FilmIcon, LockIcon, MusicIcon,
};
use crate::components::ResilientImage;
use crate::stores::media::blossom_store::{
    self, BlobPresenceState, MediaItem,
};

#[component]
pub fn BlobTable(
    items: Vec<MediaItem>,
    selected_keys: HashMap<String, ()>,
    referenced_hashes: HashSet<String>,
    active_sha: Option<String>,
    total_servers: usize,
    on_toggle_select: EventHandler<String>,
    on_inspect: EventHandler<MediaItem>,
) -> Element {
    rsx! {
        div { class: "rounded-2xl border border-border bg-card overflow-hidden",
            div { class: "overflow-x-auto",
                table { class: "w-full text-left border-collapse text-xs",
                    thead { class: "bg-muted/50 border-b border-border text-[11px] font-semibold text-muted-foreground uppercase tracking-wider",
                        tr {
                            th { class: "py-2.5 pl-3 pr-2 w-8" }
                            th { class: "py-2.5 px-2", "Blob" }
                            th { class: "py-2.5 px-2 hidden sm:table-cell", "Type" }
                            th { class: "py-2.5 px-2 text-right", "Size" }
                            th { class: "py-2.5 px-2 hidden md:table-cell", "Presence" }
                            th { class: "py-2.5 px-2 hidden lg:table-cell", "Uploaded" }
                            th { class: "py-2.5 pl-2 pr-3 text-right", "Copy" }
                        }
                    }
                    tbody { class: "divide-y divide-border/70",
                        for item in items.iter() {
                            {
                                let sha = item.sha256.clone();
                                let is_selected = selected_keys.contains_key(&sha);
                                let is_active = active_sha.as_deref() == Some(sha.as_str());
                                let is_unused = !referenced_hashes.contains(&sha.to_ascii_lowercase());
                                let short_hash = &sha[..12.min(sha.len())];
                                let is_image = item.mime_type.starts_with("image/");
                                let is_video = item.mime_type.starts_with("video/") || item.is_hls_playlist();
                                let is_audio = item.mime_type.starts_with("audio/");
                                let size_label = blossom_store::format_bytes(item.size);
                                let date_label = crate::utils::format_relative_time_or(item.uploaded, "recently");
                                let sha_toggle = sha.clone();
                                let item_inspect = item.clone();
                                let url_copy = item.url.clone();

                                let row_cls = if is_active {
                                    "bg-primary/[0.07] hover:bg-primary/[0.10] cursor-pointer transition"
                                } else if is_selected {
                                    "bg-blue-500/[0.06] hover:bg-blue-500/[0.09] cursor-pointer transition"
                                } else {
                                    "hover:bg-accent/40 cursor-pointer transition"
                                };

                                rsx! {
                                    tr {
                                        key: "{sha}",
                                        class: "{row_cls}",
                                        onclick: move |_| on_inspect.call(item_inspect.clone()),
                                        td { class: "py-2 pl-3 pr-2",
                                            button {
                                                r#type: "button",
                                                aria_label: if is_selected { "Deselect" } else { "Select" },
                                                class: if is_selected {
                                                    "w-5 h-5 rounded bg-blue-500 text-white flex items-center justify-center cursor-pointer"
                                                } else {
                                                    "w-5 h-5 rounded border border-border bg-background hover:border-primary flex items-center justify-center cursor-pointer"
                                                },
                                                onclick: move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    on_toggle_select.call(sha_toggle.clone());
                                                },
                                                if is_selected {
                                                    CheckIcon { class: "w-3 h-3".to_string() }
                                                }
                                            }
                                        }
                                        td { class: "py-2 px-2",
                                            div { class: "flex items-center gap-2.5 min-w-0",
                                                div { class: "w-9 h-9 rounded-lg overflow-hidden bg-muted shrink-0 flex items-center justify-center",
                                                    if item.is_encrypted {
                                                        LockIcon { class: "w-4 h-4 text-amber-500".to_string() }
                                                    } else if is_image {
                                                        ResilientImage {
                                                            url: item.url.clone(),
                                                            alt: format!("Blob {short_hash}"),
                                                            class: "w-full h-full object-cover".to_string(),
                                                            container_class: "w-full h-full".to_string(),
                                                            fallbacks: item.mirrors.clone(),
                                                            sha256: Some(item.sha256.clone()),
                                                            reserve_aspect: false,
                                                        }
                                                    } else if is_video {
                                                        FilmIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                                    } else if is_audio {
                                                        MusicIcon { class: "w-4 h-4 text-primary".to_string() }
                                                    } else {
                                                        FileIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                                    }
                                                }
                                                div { class: "min-w-0",
                                                    div { class: "flex items-center gap-1.5",
                                                        span { class: "font-mono text-foreground font-medium truncate",
                                                            "{short_hash}…"
                                                        }
                                                        if item.is_hls_playlist() {
                                                            span { class: "px-1.5 py-0.2 rounded bg-primary/12 text-primary text-[10px] font-semibold", "HLS" }
                                                        }
                                                        if item.is_encrypted {
                                                            span { class: "px-1.5 py-0.2 rounded bg-amber-500/15 text-amber-600 dark:text-amber-400 text-[10px] font-semibold", "Encrypted" }
                                                        }
                                                        if item.has_sunset() {
                                                            span {
                                                                title: item.earliest_sunset().unwrap_or("Expiring"),
                                                                class: "inline-flex items-center gap-0.5 px-1.5 py-0.2 rounded bg-amber-500/15 text-amber-600 dark:text-amber-400 text-[10px] font-semibold",
                                                                ClockIcon { class: "w-2.5 h-2.5".to_string() }
                                                                "Exp"
                                                            }
                                                        }
                                                        if is_unused && !item.is_encrypted {
                                                            span { class: "px-1.5 py-0.2 rounded bg-muted text-muted-foreground text-[10px]", "Unused" }
                                                        }
                                                    }
                                                    p { class: "text-[11px] text-muted-foreground truncate max-w-[240px]",
                                                        "{item.url}"
                                                    }
                                                }
                                            }
                                        }
                                        td { class: "py-2 px-2 hidden sm:table-cell font-mono text-muted-foreground",
                                            "{item.mime_type}"
                                        }
                                        td { class: "py-2 px-2 text-right font-medium text-foreground whitespace-nowrap",
                                            "{size_label}"
                                        }
                                        td { class: "py-2 px-2 hidden md:table-cell",
                                            div { class: "flex items-center gap-1.5",
                                                span { class: "font-medium text-foreground",
                                                    "{item.present_server_count()}/{total_servers.max(1)}"
                                                }
                                                div { class: "flex items-center gap-0.5",
                                                    for p in item.presence.iter().take(6) {
                                                        {
                                                            let dot_cls = match &p.state {
                                                                BlobPresenceState::Present { sunset: Some(_) } => "bg-amber-500",
                                                                BlobPresenceState::Present { sunset: None } => "bg-emerald-500",
                                                                BlobPresenceState::Missing => "bg-muted-foreground/30",
                                                                BlobPresenceState::Pending => "bg-sky-500/50 animate-pulse",
                                                                BlobPresenceState::Failed(_) => "bg-red-500/70",
                                                            };
                                                            rsx! {
                                                                span {
                                                                    key: "{p.server}",
                                                                    title: "{p.server}",
                                                                    class: "w-2 h-2 rounded-full {dot_cls}",
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        td { class: "py-2 px-2 hidden lg:table-cell text-muted-foreground whitespace-nowrap",
                                            "{date_label}"
                                        }
                                        td { class: "py-2 pl-2 pr-3 text-right",
                                            button {
                                                r#type: "button",
                                                title: "Copy primary URL",
                                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                                onclick: move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    let u = url_copy.clone();
                                                    spawn(async move {
                                                        let _ = crate::platform::clipboard::copy_to_clipboard(&u).await;
                                                    });
                                                },
                                                CopyIcon { class: "w-3.5 h-3.5".to_string() }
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
