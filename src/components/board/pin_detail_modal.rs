//! Split-pane Pin Detail Modal (NBIP-01 §15)
//! Shows full visual preview, curator Tasting Notes, reverse `#d` discovery ("Also pinned on N boards"),
//! 1-tap Repin to My Board, Zap curator, Open Original, and live NIP-22 comments on the pin.
use super::item_selector::PinToBoardModal;
use crate::components::icons::{
    ExternalLinkIcon, MapPinIcon, PinIcon, XIcon, ZapOutlineIcon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::viewers::CommentThreadSection;
use crate::components::{AuthorHeader, Modal, WotAuthorCue, ZapModal};
use crate::hooks::{use_author_metadata, use_comment_thread, use_stale_guard};
use crate::routes::Route;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::pin_boards_store::{
    fetch_boards_for_target, Pin, PinContentType, PinMetadata, PinReference, Pinboard,
};
use crate::utils::format::format_npub_short;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostr::event::EventId;

#[derive(Props, Clone, PartialEq)]
pub struct PinDetailModalProps {
    pub pin: Pin,
    #[props(default)]
    pub metadata: Option<PinMetadata>,
    #[props(default)]
    pub current_board_a_tag: Option<String>,
    pub on_close: EventHandler<()>,
}

#[component]
pub fn PinDetailModal(props: PinDetailModalProps) -> Element {
    let open = use_signal(|| true);
    let mut show_repin_modal = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut other_boards = use_signal(Vec::<Pinboard>::new);
    let mut loading_other_boards = use_signal(|| true);
    let guard = use_stale_guard();

    let pin = props.pin.clone();
    let metadata = props.metadata.clone();
    let current_board_a_tag = props.current_board_a_tag.clone();

    let d_tag = if pin.d_tag.is_empty() {
        pin.reference.d_tag_value()
    } else {
        pin.d_tag.clone()
    };

    // Reverse `#d` discovery: find other public boards pinning this same target
    let d_tag_for_fetch = d_tag.clone();
    let cur_board_for_filter = current_board_a_tag.clone();
    use_effect(use_reactive(&d_tag_for_fetch, move |d_val| {
        let stamp = guard.bump();
        loading_other_boards.set(true);
        let exclude = cur_board_for_filter.clone();
        spawn(async move {
            match fetch_boards_for_target(&d_val, 30).await {
                Ok(mut found) => {
                    if guard.is_stale(stamp) {
                        return;
                    }
                    if let Some(ref cur) = exclude {
                        found.retain(|b| &b.a_tag != cur);
                    }
                    other_boards.set(found);
                }
                Err(e) => {
                    log::debug!("Reverse #d lookup failed: {}", e);
                }
            }
            if !guard.is_stale(stamp) {
                loading_other_boards.set(false);
            }
        });
    }));

    let curator_meta = use_author_metadata(pin.pubkey.clone());
    let curator_name = curator_meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| format_npub_short(&pin.pubkey));
    let curator_pic = curator_meta.read().as_ref().and_then(|m| m.picture.clone());
    let curator_lud16 = curator_meta.read().as_ref().and_then(|m| m.lud16.clone());
    let curator_lud06 = curator_meta.read().as_ref().and_then(|m| m.lud06.clone());

    let content_type = metadata
        .as_ref()
        .and_then(|m| m.content_type.clone())
        .unwrap_or_else(|| pin.content_type());
    let title = metadata
        .as_ref()
        .and_then(|m| m.title.clone())
        .or_else(|| pin.title.clone())
        .unwrap_or_else(|| content_type.display_name().to_string());
    let image_url = pin
        .image
        .clone()
        .filter(|u| is_valid_http_url(u))
        .or_else(|| {
            metadata
                .as_ref()
                .and_then(|m| m.image.clone())
                .filter(|u| is_valid_http_url(u))
        })
        .or_else(|| {
            if matches!(content_type, PinContentType::Image) {
                let raw = pin.reference.display_ref();
                if is_valid_http_url(&raw) {
                    Some(raw)
                } else {
                    None
                }
            } else {
                None
            }
        });
    let summary = metadata.as_ref().and_then(|m| m.summary.clone());
    let tasting_notes = if pin.content.trim().is_empty() {
        None
    } else {
        Some(pin.content.trim().to_string())
    };
    let section_labels = pin.section_labels();

    let original_url = match &pin.reference {
        PinReference::External { content, .. } => {
            let s = content.to_string();
            if is_valid_http_url(&s) {
                Some(s)
            } else {
                None
            }
        }
        _ => None,
    };
    let internal_route = super::item_card::resolve_pin_route(&pin.reference, &content_type);

    let root_event_id = use_memo(use_reactive(&pin.event_id, |eid| {
        EventId::from_hex(&eid).ok()
    }));
    let comment_thread = use_comment_thread(root_event_id);

    rsx! {
        Modal {
            open,
            size: ModalSize::Lg,
            class: "bg-background p-0 mx-4 max-h-[88vh] overflow-hidden flex flex-col".to_string(),
            on_close: Some(EventHandler::new(move |_| props.on_close.call(()))),
            // Top bar
            div { class: "flex items-center justify-between gap-3 px-5 py-3.5 border-b border-border/70 shrink-0",
                div { class: "flex items-center gap-2 min-w-0",
                    span { class: "px-2 py-0.5 text-[11px] font-semibold rounded-full bg-primary/10 text-primary shrink-0",
                        "{content_type.display_name()}"
                    }
                    DialogTitle { class: "text-base font-bold truncate", "{title}" }
                }
                div { class: "flex items-center gap-1.5 shrink-0",
                    if *HAS_SIGNER.read() {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| show_repin_modal.set(true),
                            PinIcon { class: "w-3.5 h-3.5".to_string(), filled: true }
                            "Save to Board"
                        }
                        button {
                            r#type: "button",
                            class: "p-1.5 rounded-full hover:bg-accent text-amber-500 transition cursor-pointer",
                            title: "Zap curator",
                            onclick: move |_| show_zap_modal.set(true),
                            ZapOutlineIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                        onclick: move |_| props.on_close.call(()),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }

            // Split-pane body
            div { class: "overflow-y-auto scrollbar-styled flex-1 grid grid-cols-1 md:grid-cols-12",
                // Left: Visual preview
                div { class: "md:col-span-6 bg-muted/30 flex flex-col justify-between border-b md:border-b-0 md:border-r border-border/60",
                    if let Some(ref img_url) = image_url {
                        div { class: "w-full flex-1 flex items-center justify-center bg-black/5 dark:bg-black/30 min-h-[220px] max-h-[460px] overflow-hidden",
                            img {
                                src: "{img_url}",
                                alt: "{title}",
                                class: "w-full h-full object-contain",
                            }
                        }
                    } else {
                        div { class: "w-full min-h-[200px] flex-1 flex items-center justify-center p-8",
                            super::item_card::PinPlaceholderGraphic { content_type: content_type.clone() }
                        }
                    }
                    // Open original bar
                    div { class: "px-4 py-3 border-t border-border/60 flex items-center justify-between gap-2 bg-background/60",
                        if let Some(geo) = pin.geo {
                            span { class: "inline-flex items-center gap-1 text-xs text-muted-foreground",
                                MapPinIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                {format!("{:.4}, {:.4}", geo.lat, geo.lon)}
                            }
                        } else {
                            span { class: "text-xs text-muted-foreground truncate",
                                "{content_type.display_name()}"
                            }
                        }
                        if let Some(ref route) = internal_route {
                            Link {
                                to: route.clone(),
                                class: "inline-flex items-center gap-1.5 text-xs font-semibold text-primary hover:underline",
                                onclick: move |_| props.on_close.call(()),
                                "Open Original"
                                ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        } else if let Some(ref url) = original_url {
                            a {
                                href: "{url}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                class: "inline-flex items-center gap-1.5 text-xs font-semibold text-primary hover:underline",
                                "Open Link"
                                ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                }

                // Right: Curator tasting notes, reverse #d discovery, and comments
                div { class: "md:col-span-6 p-5 space-y-5",
                    // Curator header
                    AuthorHeader {
                        pubkey: pin.pubkey.clone(),
                        name: curator_name.clone(),
                        picture: curator_pic.clone(),
                        badge: Some(rsx! { WotAuthorCue { author_pubkey: pin.pubkey.clone() } }),
                        subtitle: Some(rsx! {
                            span { class: "text-xs text-muted-foreground", "Pinned this item" }
                        }),
                    }

                    // Curator Tasting Notes quote
                    if let Some(ref notes) = tasting_notes {
                        blockquote { class: "pl-3.5 py-2 pr-3 border-l-2 border-primary bg-primary/5 rounded-r-lg text-sm text-foreground italic",
                            "\"{notes}\""
                        }
                    }

                    if let Some(ref desc) = summary {
                        p { class: "text-sm text-muted-foreground leading-relaxed", "{desc}" }
                    }

                    if !section_labels.is_empty() || !pin.tags.is_empty() {
                        div { class: "flex flex-wrap gap-1.5",
                            for label in section_labels.iter() {
                                span {
                                    key: "sec-{label}",
                                    class: "px-2 py-0.5 text-xs font-medium rounded-full bg-primary/10 text-primary",
                                    "{label}"
                                }
                            }
                            for tag in pin.tags.iter().take(6) {
                                span {
                                    key: "tag-{tag}",
                                    class: "px-2 py-0.5 text-xs rounded-full bg-muted text-muted-foreground",
                                    "#{tag}"
                                }
                            }
                        }
                    }

                    // Reverse `#d` Discovery: "Also pinned on N boards"
                    div { class: "pt-3 border-t border-border/60 space-y-2",
                        div { class: "flex items-center justify-between",
                            h4 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                if *loading_other_boards.read() {
                                    "Discovering related boards..."
                                } else {
                                    {
                                        let n = other_boards.read().len();
                                        if n == 0 {
                                            "No other public boards yet".to_string()
                                        } else if n == 1 {
                                            "Also pinned on 1 board".to_string()
                                        } else {
                                            format!("Also pinned on {n} boards")
                                        }
                                    }
                                }
                            }
                        }
                        if !other_boards.read().is_empty() {
                            div { class: "flex flex-wrap gap-2",
                                for b in other_boards.read().iter().take(8) {
                                    Link {
                                        key: "{b.a_tag}",
                                        to: Route::PinBoardDetail { naddr: b.naddr.clone() },
                                        onclick: move |_| props.on_close.call(()),
                                        class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted hover:bg-accent text-foreground transition",
                                        PinIcon { class: "w-3 h-3 text-primary".to_string(), filled: false }
                                        span { class: "max-w-[160px] truncate", "{b.display_title()}" }
                                    }
                                }
                            }
                        }
                    }

                    // Live comments on the pin event
                    div { class: "pt-3 border-t border-border/60",
                        CommentThreadSection {
                            thread: comment_thread,
                            root: pin.event.clone(),
                        }
                    }
                }
            }
        }

        if *show_repin_modal.read() {
            PinToBoardModal {
                content_type: content_type.clone(),
                reference: pin.reference.clone(),
                title: Some(title.clone()),
                image: image_url.clone(),
                geo: pin.geo,
                on_close: move |_| show_repin_modal.set(false),
            }
        }

        if *show_zap_modal.read() {
            ZapModal {
                recipient_pubkey: pin.pubkey.clone(),
                recipient_name: curator_name,
                lud16: curator_lud16,
                lud06: curator_lud06,
                event_id: Some(pin.event_id.clone()),
                on_close: move |_| show_zap_modal.set(false),
            }
        }
    }
}
