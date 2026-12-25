use crate::components::ResilientImage;
use crate::stores::media::LightboxImage;
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct ImageGridProps {
    pub images: Vec<LightboxImage>,
    pub on_open: EventHandler<usize>,
}

#[component]
pub fn ImageGrid(props: ImageGridProps) -> Element {
    if props.images.is_empty() {
        return rsx! {};
    }

    let visible_count = props.images.len().min(4);
    let hidden_count = props.images.len().saturating_sub(4);
    let visible_images = &props.images[..visible_count];

    rsx! {
        match props.images.len() {
            1 => rsx! {
                div { class: "my-2",
                    ImageTile {
                        image: visible_images[0].clone(),
                        index: 0,
                        class: String::new(),
                        natural: true,
                        overlay_text: None,
                        on_open: props.on_open,
                    }
                }
            },
            2 => rsx! {
                div { class: "my-2 grid grid-cols-2 gap-2",
                    for (index, image) in visible_images.iter().cloned().enumerate() {
                        ImageTile {
                            key: "grid-2-{index}",
                            image,
                            index,
                            class: "aspect-square w-full".to_string(),
                            overlay_text: None,
                            on_open: props.on_open,
                        }
                    }
                }
            },
            3 => rsx! {
                div { class: "my-2 space-y-2",
                    ImageTile {
                        image: visible_images[0].clone(),
                        index: 0,
                        class: "aspect-[16/9] w-full".to_string(),
                        overlay_text: None,
                        on_open: props.on_open,
                    }
                    div { class: "grid grid-cols-2 gap-2",
                        for (offset, image) in visible_images[1..].iter().cloned().enumerate() {
                            ImageTile {
                                key: "grid-3-{offset}",
                                image,
                                index: offset + 1,
                                class: "aspect-square w-full".to_string(),
                                overlay_text: None,
                                on_open: props.on_open,
                            }
                        }
                    }
                }
            },
            _ => rsx! {
                div { class: "my-2 grid grid-cols-2 gap-2",
                    for (index, image) in visible_images.iter().cloned().enumerate() {
                        ImageTile {
                            key: "grid-many-{index}",
                            image,
                            index,
                            class: "aspect-square w-full".to_string(),
                            overlay_text: if hidden_count > 0 && index == visible_count - 1 {
                                Some(format!("+{}", hidden_count))
                            } else {
                                None
                            },
                            on_open: props.on_open,
                        }
                    }
                }
            },
        }
    }
}

#[derive(Props, Clone, PartialEq)]
struct ImageTileProps {
    image: LightboxImage,
    index: usize,
    class: String,
    #[props(default)]
    overlay_text: Option<String>,
    #[props(default)]
    natural: bool,
    on_open: EventHandler<usize>,
}

#[component]
fn ImageTile(props: ImageTileProps) -> Element {
    let alt_text = props
        .image
        .alt
        .clone()
        .map(|alt| alt.trim().to_string())
        .filter(|alt| !alt.is_empty())
        .unwrap_or_else(|| format!("Image {}", props.index + 1));
    let (outer_class, container_class, img_class, reserve_aspect) = if props.natural {
        (
            "group relative block w-full overflow-hidden rounded-lg border border-border cursor-pointer"
                .to_string(),
            "w-full max-h-[36rem] flex items-center justify-center".to_string(),
            "w-full h-full max-h-[36rem] object-contain transition duration-200 group-hover:opacity-90"
                .to_string(),
            true,
        )
    } else {
        (
            format!(
                "group relative overflow-hidden rounded-lg border border-border bg-muted {}",
                props.class
            ),
            "h-full w-full".to_string(),
            "h-full w-full object-cover transition duration-200 group-hover:scale-[1.02]"
                .to_string(),
            false,
        )
    };

    rsx! {
        button {
            r#type: "button",
            class: "{outer_class}",
            onclick: move |evt: MouseEvent| {
                evt.stop_propagation();
                props.on_open.call(props.index);
            },
            ResilientImage {
                url: props.image.url.clone(),
                alt: alt_text,
                container_class,
                class: img_class,
                dim: props.image.dim,
                blurhash: props.image.blurhash.clone(),
                thumbhash: props.image.thumbhash.clone(),
                fallbacks: props.image.fallbacks.clone(),
                sha256: props.image.sha256.clone(),
                author_pubkey: props.image.author_pubkey.clone(),
                reserve_aspect,
            }
            if let Some(overlay) = props.overlay_text.clone() {
                div { class: "absolute inset-0 flex items-center justify-center bg-black/55 text-2xl font-semibold text-white",
                    "{overlay}"
                }
            }
        }
    }
}
