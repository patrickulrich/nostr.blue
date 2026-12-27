//! ImageCarousel component — product image gallery with `SensitiveGuard`,
//! `ResilientImage`, SVG navigation controls, and 1-tap `MediaLightbox` zoom.

use crate::components::icons::{ChevronLeftAlt2Icon, ChevronRightAlt2Icon, ShoppingBagIcon};
use crate::components::{ResilientImage, SensitiveGuard};
use crate::stores::media::{open_lightbox, LightboxImage};
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct ImageCarouselProps {
    pub images: Vec<String>,
    #[props(default)]
    pub alt: Option<String>,
    #[props(default)]
    pub image_alts: Vec<Option<String>>,
    #[props(default)]
    pub content_warning: Option<String>,
}

/// Product image gallery with fullscreen lightbox zoom and scrollable thumbnails.
#[component]
pub fn ImageCarousel(props: ImageCarouselProps) -> Element {
    let mut current_index = use_signal(|| 0usize);
    let images = props.images.clone();
    let fallback_alt = props.alt.clone().unwrap_or_default();

    {
        let image_count = images.len();
        use_effect(use_reactive(&image_count, move |count| {
            let current = *current_index.peek();
            if count == 0 {
                current_index.set(0);
            } else if current >= count {
                current_index.set(count - 1);
            }
        }));
    }

    if images.is_empty() {
        return rsx! {
            div { class: "aspect-square bg-muted/50 border border-border/70 rounded-2xl flex flex-col items-center justify-center gap-2 text-muted-foreground/60",
                ShoppingBagIcon { class: "w-12 h-12" }
                span { class: "text-xs font-medium", "No product photos" }
            }
        };
    }

    let current = (*current_index.read()).min(images.len().saturating_sub(1));
    let image_count = images.len();
    let current_image = images.get(current).cloned().unwrap_or_default();
    let current_alt = props
        .image_alts
        .get(current)
        .and_then(|a| a.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| fallback_alt.clone());

    let lightbox_items: Vec<LightboxImage> = images
        .iter()
        .enumerate()
        .map(|(i, url)| {
            let item_alt = props
                .image_alts
                .get(i)
                .and_then(|a| a.clone())
                .filter(|s| !s.trim().is_empty())
                .or_else(|| (!fallback_alt.is_empty()).then(|| fallback_alt.clone()));
            LightboxImage::simple(url.clone(), item_alt)
        })
        .collect();

    rsx! {
        div { class: "space-y-3",
            SensitiveGuard { reason: props.content_warning.clone(),
                div { class: "aspect-square bg-muted/40 border border-border/70 rounded-2xl overflow-hidden relative group",
                    button {
                        r#type: "button",
                        aria_label: "Zoom product image",
                        class: "block w-full h-full cursor-zoom-in focus:outline-hidden",
                        onclick: move |_| open_lightbox(lightbox_items.clone(), current),
                        ResilientImage {
                            url: current_image,
                            alt: current_alt,
                            class: "w-full h-full object-contain".to_string(),
                        }
                    }

                    if image_count > 1 {
                        button {
                            r#type: "button",
                            aria_label: "Previous image",
                            class: "absolute left-2.5 top-1/2 -translate-y-1/2 w-9 h-9 bg-background/85 hover:bg-background text-foreground border border-border/70 shadow-sm backdrop-blur-sm rounded-full flex items-center justify-center transition cursor-pointer",
                            onclick: move |evt| {
                                evt.stop_propagation();
                                let idx = *current_index.read();
                                current_index.set((idx + image_count - 1) % image_count);
                            },
                            ChevronLeftAlt2Icon { class: "w-4.5 h-4.5" }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Next image",
                            class: "absolute right-2.5 top-1/2 -translate-y-1/2 w-9 h-9 bg-background/85 hover:bg-background text-foreground border border-border/70 shadow-sm backdrop-blur-sm rounded-full flex items-center justify-center transition cursor-pointer",
                            onclick: move |evt| {
                                evt.stop_propagation();
                                let idx = *current_index.read();
                                current_index.set((idx + 1) % image_count);
                            },
                            ChevronRightAlt2Icon { class: "w-4.5 h-4.5" }
                        }
                        div { class: "absolute bottom-2.5 left-1/2 -translate-x-1/2 flex gap-1.5 px-2 py-1 rounded-full bg-background/70 backdrop-blur-sm",
                            for i in 0..image_count {
                                button {
                                    key: "dot-{i}",
                                    r#type: "button",
                                    aria_label: "View image {i + 1}",
                                    class: if i == current {
                                        "w-2 h-2 rounded-full bg-primary transition cursor-pointer"
                                    } else {
                                        "w-2 h-2 rounded-full bg-muted-foreground/45 hover:bg-muted-foreground/80 transition cursor-pointer"
                                    },
                                    onclick: move |evt| {
                                        evt.stop_propagation();
                                        current_index.set(i);
                                    },
                                }
                            }
                        }
                    }
                }
            }

            if image_count > 1 {
                div { class: "flex gap-2 overflow-x-auto scrollbar-hide pb-1",
                    for (i, img) in images.iter().enumerate() {
                        button {
                            key: "thumb-{i}",
                            r#type: "button",
                            aria_label: "Select photo {i + 1}",
                            class: if i == current {
                                "w-16 h-16 shrink-0 rounded-xl overflow-hidden ring-2 ring-primary ring-offset-2 ring-offset-background transition cursor-pointer"
                            } else {
                                "w-16 h-16 shrink-0 rounded-xl overflow-hidden border border-border/70 opacity-70 hover:opacity-100 transition cursor-pointer"
                            },
                            onclick: move |_| current_index.set(i),
                            ResilientImage {
                                url: img.clone(),
                                alt: format!("Photo {}", i + 1),
                                class: "w-full h-full object-cover".to_string(),
                            }
                        }
                    }
                }
            }
        }
    }
}
