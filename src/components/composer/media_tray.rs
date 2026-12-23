//! Shared media attachment tray with Blossom uploads, reorder controls, and
//! inline NIP-92 `imeta` Alt-Text editing.

use crate::components::icons::{
    ChevronLeftAltIcon, ChevronRightAltIcon, PlusIcon, XIcon,
};
use crate::components::MediaUploader;
use dioxus::prelude::*;

/// One attached media item tracked inside a composer tray.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerMediaItem {
    pub url: String,
    pub alt: String,
    pub is_video: bool,
}

impl ComposerMediaItem {
    pub fn image(url: String) -> Self {
        Self {
            url,
            alt: String::new(),
            is_video: false,
        }
    }

    pub fn video(url: String) -> Self {
        Self {
            url,
            alt: String::new(),
            is_video: true,
        }
    }
}

/// Multi-item media gallery with drag/upload via Blossom, reorder buttons,
/// always-accessible remove buttons, and per-item NIP-92 `imeta` alt-text.
#[component]
pub fn ComposerMediaTray(
    mut items: Signal<Vec<ComposerMediaItem>>,
    #[props(default = "image/*")] accept: &'static str,
    #[props(default = true)] allow_multiple: bool,
    #[props(default = "Upload Media".to_string())] button_label: String,
    #[props(default = 10 * 1024 * 1024)] max_bytes: usize,
    #[props(default = false)] disabled: bool,
) -> Element {
    let mut show_uploader = use_signal(move || items.peek().is_empty());
    let mut editing_alt_idx = use_signal(|| None::<usize>);

    let list = items.read().clone();
    let count = list.len();
    let is_video_accept = accept.starts_with("video/");

    let handle_uploaded = move |url: String| {
        let item = if is_video_accept {
            ComposerMediaItem::video(url)
        } else {
            ComposerMediaItem::image(url)
        };
        if allow_multiple {
            items.write().push(item);
        } else {
            items.set(vec![item]);
            show_uploader.set(false);
        }
    };

    rsx! {
        div { class: "space-y-3",
            if !list.is_empty() {
                div {
                    class: if allow_multiple {
                        "grid grid-cols-1 sm:grid-cols-2 gap-3"
                    } else {
                        "space-y-3"
                    },
                    for (idx, item) in list.iter().enumerate() {
                        {
                            let url_for_alt = item.url.clone();
                            let alt_val = item.alt.clone();
                            let has_alt = !alt_val.trim().is_empty();
                            let is_editing_alt = *editing_alt_idx.read() == Some(idx);
                            rsx! {
                                div {
                                    key: "media-{idx}-{item.url}",
                                    class: "rounded-xl border border-border bg-background overflow-hidden flex flex-col",
                                    div { class: "relative aspect-video bg-muted/60 overflow-hidden",
                                        if item.is_video {
                                            video {
                                                src: "{item.url}",
                                                class: "w-full h-full object-contain bg-black",
                                                controls: true,
                                            }
                                        } else {
                                            img {
                                                src: "{item.url}",
                                                alt: if has_alt { "{alt_val}" } else { "Uploaded attachment" },
                                                class: "w-full h-full object-cover",
                                            }
                                        }
                                        // Top action overlay (always visible for touch ergonomics)
                                        if !disabled {
                                            div { class: "absolute top-2 right-2 flex items-center gap-1",
                                                if allow_multiple && count > 1 {
                                                    button {
                                                        r#type: "button",
                                                        aria_label: "Move left",
                                                        disabled: idx == 0,
                                                        class: "w-7 h-7 rounded-full bg-black/70 hover:bg-black/85 text-white flex items-center justify-center disabled:opacity-35 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            let mut v = items.write();
                                                            if idx > 0 && idx < v.len() {
                                                                v.swap(idx, idx - 1);
                                                            }
                                                        },
                                                        ChevronLeftAltIcon { class: "w-4 h-4".to_string() }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        aria_label: "Move right",
                                                        disabled: idx + 1 >= count,
                                                        class: "w-7 h-7 rounded-full bg-black/70 hover:bg-black/85 text-white flex items-center justify-center disabled:opacity-35 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            let mut v = items.write();
                                                            if idx + 1 < v.len() {
                                                                v.swap(idx, idx + 1);
                                                            }
                                                        },
                                                        ChevronRightAltIcon { class: "w-4 h-4".to_string() }
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    aria_label: "Remove attachment",
                                                    class: "w-7 h-7 rounded-full bg-black/70 hover:bg-red-600 text-white flex items-center justify-center transition cursor-pointer",
                                                    onclick: move |_| {
                                                        let mut v = items.write();
                                                        if idx < v.len() {
                                                            v.remove(idx);
                                                        }
                                                        if v.is_empty() {
                                                            show_uploader.set(true);
                                                        }
                                                        if *editing_alt_idx.peek() == Some(idx) {
                                                            editing_alt_idx.set(None);
                                                        }
                                                    },
                                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                            // Bottom-left ALT badge toggle (NIP-92 imeta alt)
                                            button {
                                                r#type: "button",
                                                class: if has_alt {
                                                    "absolute bottom-2 left-2 px-2 py-0.5 rounded-md text-[11px] font-bold tracking-wide bg-blue-500 text-white shadow cursor-pointer"
                                                } else {
                                                    "absolute bottom-2 left-2 px-2 py-0.5 rounded-md text-[11px] font-semibold tracking-wide bg-black/70 hover:bg-black/85 text-white/90 cursor-pointer"
                                                },
                                                onclick: move |_| {
                                                    let cur = *editing_alt_idx.peek();
                                                    editing_alt_idx.set(if cur == Some(idx) { None } else { Some(idx) });
                                                },
                                                if has_alt { "ALT ✓" } else { "+ ALT" }
                                            }
                                        }
                                    }
                                    if is_editing_alt {
                                        div { class: "p-2.5 border-t border-border bg-card flex items-center gap-2",
                                            input {
                                                r#type: "text",
                                                disabled,
                                                value: "{alt_val}",
                                                placeholder: "Describe this media for screen readers (NIP-92 alt)…",
                                                class: "flex-1 px-2.5 py-1.5 text-xs rounded-lg bg-background border border-border text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                                oninput: move |e| {
                                                    let next_alt = e.value();
                                                    crate::stores::media::imeta::set_alt_text(
                                                        &url_for_alt,
                                                        if next_alt.trim().is_empty() {
                                                            None
                                                        } else {
                                                            Some(next_alt.clone())
                                                        },
                                                    );
                                                    let mut v = items.write();
                                                    if let Some(slot) = v.get_mut(idx) {
                                                        slot.alt = next_alt;
                                                    }
                                                },
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-2.5 py-1 text-xs font-semibold rounded-lg bg-blue-500/12 text-blue-500 hover:bg-blue-500/20 cursor-pointer",
                                                onclick: move |_| editing_alt_idx.set(None),
                                                "Done"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if *show_uploader.read() && !disabled {
                MediaUploader {
                    accept,
                    button_label,
                    max_bytes,
                    on_upload: handle_uploaded,
                }
            } else if allow_multiple && !disabled {
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl text-xs font-semibold border border-dashed border-border hover:border-blue-500/50 hover:bg-blue-500/5 text-foreground transition cursor-pointer",
                    onclick: move |_| show_uploader.set(true),
                    PlusIcon { class: "w-4 h-4 text-blue-500".to_string() }
                    "Add another file"
                }
            }
        }
    }
}
