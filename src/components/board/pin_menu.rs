//! Pin Menu Component
//! 3-dot menu for pin cards with per-board unpin, pin-to-board, copy link, mute, report, and global delete.
use super::item_selector::PinToBoardModal;
use crate::components::icons::{
    CopyIcon, PinIcon, TrashBinIcon, WarningTriangleAlt2Icon, XIcon,
};
use crate::components::{ActionMenuPanel, ActionMenuTrigger, ConfirmModal, ReportModal};
use crate::platform::clipboard::copy_to_clipboard;
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::stores::pin_boards_store::{
    delete_pin, remove_pin_from_board, BoardDomainId, Pin, PinContentType, PinGeoHint, PinReference,
};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::*;
use std::time::Duration;

/// Data passed when requesting to pin content to a board
#[derive(Clone, Debug, PartialEq)]
pub struct PinToBoardRequest {
    pub reference: PinReference,
    pub content_type: PinContentType,
    pub title: Option<String>,
    pub image: Option<String>,
    pub geo: Option<PinGeoHint>,
    pub domain_preset: Option<BoardDomainId>,
}

#[derive(Props, Clone, PartialEq)]
pub struct PinMenuProps {
    /// The pin to show menu for
    pub pin: Pin,
    /// Whether current user owns this pin
    pub is_owner: bool,
    /// Current board coordinate (`30067:<hex>:<d>`) when viewed inside a board.
    /// Enables true per-board unpin without deleting the pin from other boards.
    #[props(default)]
    pub current_board_a_tag: Option<String>,
    /// Optional callback when pin is removed from the current board (or deleted everywhere)
    #[props(default)]
    pub on_delete: Option<EventHandler<String>>,
    /// Optional callback when "Pin to Board" is requested.
    /// If provided, the modal won't be rendered internally - parent handles it.
    #[props(default)]
    pub on_pin_to_board: Option<EventHandler<PinToBoardRequest>>,
}

#[component]
pub fn PinMenu(props: PinMenuProps) -> Element {
    let mut is_open = use_signal(|| false);
    let mut show_pin_to_board_modal = use_signal(|| false);
    let mut show_report_modal = use_signal(|| false);
    let mut show_delete_confirm = use_signal(|| false);
    let mut is_deleting = use_signal(|| false);
    let mut is_removing = use_signal(|| false);
    let toast = consume_toast();
    let pin = props.pin.clone();
    let pin_for_modal = pin.clone();
    let pin_for_copy = pin.clone();
    let pin_for_delete = pin.clone();
    let pin_for_remove = pin.clone();
    let pin_for_mute = pin.clone();
    let pin_for_report = pin.clone();
    let is_owner = props.is_owner;
    let on_delete = props.on_delete;
    let on_pin_to_board = props.on_pin_to_board;
    let current_board_a_tag = props.current_board_a_tag.clone();
    let author_pubkey = pin.pubkey.clone();
    let has_other_boards = current_board_a_tag
        .as_ref()
        .is_some_and(|cur| pin.board_addresses.iter().any(|a| a != cur));

    rsx! {
        div { class: "relative",
            ActionMenuTrigger {
                label: "Pin actions".to_string(),
                is_open,
                class: "p-1.5 rounded-full hover:bg-accent transition-colors text-muted-foreground hover:text-foreground".to_string(),
                icon_class: "h-4 w-4".to_string(),
            }
            if *is_open.read() {
                ActionMenuPanel {
                    label: "Pin actions".to_string(),
                    is_open,
                    if *HAS_SIGNER.read() {
                        button {
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            onclick: {
                                let pin_ref = pin_for_modal.reference.clone();
                                let pin_title = pin_for_modal.title.clone();
                                let pin_image = pin_for_modal.image.clone();
                                let pin_geo = pin_for_modal.geo;
                                let content_type = pin_for_modal.content_type();
                                let callback = on_pin_to_board;
                                move |e: MouseEvent| {
                                    e.stop_propagation();
                                    is_open.set(false);
                                    if let Some(handler) = callback {
                                        handler.call(PinToBoardRequest {
                                            reference: pin_ref.clone(),
                                            content_type: content_type.clone(),
                                            title: pin_title.clone(),
                                            image: pin_image.clone(),
                                            geo: pin_geo,
                                            domain_preset: None,
                                        });
                                    } else {
                                        show_pin_to_board_modal.set(true);
                                    }
                                }
                            },
                            PinIcon { class: "w-4 h-4".to_string(), filled: false }
                            span { class: "text-sm", "Save to Board" }
                        }
                    }
                    if *HAS_SIGNER.read() {
                        button {
                            class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-muted-foreground",
                            onclick: {
                                let pin = pin_for_mute.clone();
                                let toast_api = toast;
                                move |e: MouseEvent| {
                                    e.stop_propagation();
                                    is_open.set(false);
                                    let event_id_to_mute = match &pin.reference {
                                        PinReference::Event { id, .. } => Some(id.clone()),
                                        _ => None,
                                    };
                                    if let Some(eid) = event_id_to_mute {
                                        spawn(async move {
                                            match nostr_client::mute_post(eid).await {
                                                Ok(_) => {
                                                    toast_api.success(
                                                        "Muted".to_string(),
                                                        ToastOptions::new()
                                                            .description("Content muted")
                                                            .duration(Duration::from_secs(2))
                                                            .permanent(false),
                                                    );
                                                }
                                                Err(e) => {
                                                    log::error!("Failed to mute content: {}", e);
                                                    toast_api.error(
                                                        "Error".to_string(),
                                                        ToastOptions::new()
                                                            .description("Failed to mute content")
                                                            .duration(Duration::from_secs(2))
                                                            .permanent(false),
                                                    );
                                                }
                                            }
                                        });
                                    } else {
                                        toast_api.error(
                                            "Cannot mute".to_string(),
                                            ToastOptions::new()
                                                .description("This content type cannot be muted")
                                                .duration(Duration::from_secs(2))
                                                .permanent(false),
                                        );
                                    }
                                }
                            },
                            svg {
                                "aria-hidden": "true",
                                class: "w-4 h-4",
                                fill: "none",
                                stroke: "currentColor",
                                view_box: "0 0 24 24",
                                path {
                                    stroke_linecap: "round",
                                    stroke_linejoin: "round",
                                    stroke_width: "2",
                                    d: "M5.586 15H4a1 1 0 01-1-1v-4a1 1 0 011-1h1.586l4.707-4.707C10.923 3.663 12 4.109 12 5v14c0 .891-1.077 1.337-1.707.707L5.586 15z",
                                }
                                path {
                                    stroke_linecap: "round",
                                    stroke_linejoin: "round",
                                    stroke_width: "2",
                                    d: "M17 14l2-2m0 0l2-2m-2 2l-2-2m2 2l2 2",
                                }
                            }
                            span { class: "text-sm", "Mute content" }
                        }
                    }
                    button {
                        class: crate::components::action_menu::MENU_ITEM_CLASS,
                        "role": "menuitem",
                        onclick: {
                            let pin = pin_for_copy.clone();
                            let toast_api = toast;
                            move |e: MouseEvent| {
                                e.stop_propagation();
                                is_open.set(false);
                                if let Ok(event_id) = EventId::from_hex(&pin.event_id) {
                                    let nevent_uri = format!(
                                        "nostr:{}",
                                        event_id.to_bech32().expect("infallible"),
                                    );
                                    spawn(async move {
                                        match copy_to_clipboard(&nevent_uri).await {
                                            Ok(_) => {
                                                toast_api.success(
                                                    "Copied!".to_string(),
                                                    ToastOptions::new()
                                                        .description("Pin link copied to clipboard")
                                                        .duration(Duration::from_secs(2))
                                                        .permanent(false),
                                                );
                                            }
                                            Err(_) => {
                                                toast_api.error(
                                                    "Error".to_string(),
                                                    ToastOptions::new()
                                                        .description("Failed to copy to clipboard")
                                                        .duration(Duration::from_secs(2))
                                                        .permanent(false),
                                                );
                                            }
                                        }
                                    });
                                } else {
                                    toast_api.error(
                                        "Error".to_string(),
                                        ToastOptions::new()
                                            .description("Invalid pin ID")
                                            .duration(Duration::from_secs(2))
                                            .permanent(false),
                                    );
                                }
                            }
                        },
                        CopyIcon { class: "w-4 h-4".to_string() }
                        span { class: "text-sm", "Copy pin link" }
                    }
                    if *HAS_SIGNER.read() {
                        button {
                            class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-muted-foreground",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                show_report_modal.set(true);
                                is_open.set(false);
                            },
                            WarningTriangleAlt2Icon { class: "w-4 h-4".to_string() }
                            span { class: "text-sm", "Report" }
                        }
                    }
                    if is_owner {
                        div { class: "h-px bg-border my-1" }
                        if let Some(ref board_a_tag) = current_board_a_tag {
                            button {
                                class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-foreground",
                                disabled: *is_removing.read(),
                                onclick: {
                                    let pin_clone = pin_for_remove.clone();
                                    let board_a_tag = board_a_tag.clone();
                                    let toast_api = toast;
                                    move |e: MouseEvent| {
                                        e.stop_propagation();
                                        is_open.set(false);
                                        is_removing.set(true);
                                        let event_id = pin_clone.event_id.clone();
                                        let pin_inner = pin_clone.clone();
                                        let board_inner = board_a_tag.clone();
                                        spawn(async move {
                                            match remove_pin_from_board(&pin_inner, &board_inner).await {
                                                Ok(_) => {
                                                    toast_api.success(
                                                        "Removed".to_string(),
                                                        ToastOptions::new()
                                                            .description(if has_other_boards {
                                                                "Removed from this board (kept on your other boards)"
                                                            } else {
                                                                "Moved to your Pin Inbox"
                                                            })
                                                            .duration(Duration::from_secs(2))
                                                            .permanent(false),
                                                    );
                                                    if let Some(handler) = on_delete {
                                                        handler.call(event_id);
                                                    }
                                                }
                                                Err(err) => {
                                                    log::error!("Failed to remove pin from board: {}", err);
                                                    toast_api.error(
                                                        "Error".to_string(),
                                                        ToastOptions::new()
                                                            .description("Failed to remove pin from board")
                                                            .duration(Duration::from_secs(2))
                                                            .permanent(false),
                                                    );
                                                }
                                            }
                                            is_removing.set(false);
                                        });
                                    }
                                },
                                XIcon { class: "w-4 h-4".to_string() }
                                span { class: "text-sm",
                                    if *is_removing.read() {
                                        "Removing..."
                                    } else {
                                        "Remove from this board"
                                    }
                                }
                            }
                        }
                        button {
                            class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-red-500 hover:text-red-600",
                            disabled: *is_deleting.read(),
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                show_delete_confirm.set(true);
                                is_open.set(false);
                            },
                            TrashBinIcon { class: "w-4 h-4".to_string() }
                            span { class: "text-sm",
                                if *is_deleting.read() {
                                    "Deleting..."
                                } else if has_other_boards {
                                    "Delete pin everywhere"
                                } else {
                                    "Delete pin"
                                }
                            }
                        }
                    }
                }
            }
            if *show_delete_confirm.read() {
                ConfirmModal {
                    title: if has_other_boards {
                        "Delete Pin Everywhere?".to_string()
                    } else {
                        "Delete Pin?".to_string()
                    },
                    message: if has_other_boards {
                        "This permanently deletes the pin across ALL of your boards. To remove it only from this board, choose \"Remove from this board\" instead.".to_string()
                    } else {
                        "This will permanently delete this pin. This action cannot be undone.".to_string()
                    },
                    confirm_text: Some("Delete".to_string()),
                    cancel_text: Some("Cancel".to_string()),
                    busy: *is_deleting.read(),
                    on_cancel: move |_| show_delete_confirm.set(false),
                    on_confirm: EventHandler::new(move |_| {
                        is_deleting.set(true);
                        let event_id = pin_for_delete.event_id.clone();
                        spawn(async move {
                            match delete_pin(&event_id).await {
                                Ok(_) => {
                                    toast.success(
                                        "Deleted".to_string(),
                                        ToastOptions::new()
                                            .description("Pin deleted")
                                            .duration(Duration::from_secs(2))
                                            .permanent(false),
                                    );
                                    show_delete_confirm.set(false);
                                    if let Some(handler) = on_delete {
                                        handler.call(event_id);
                                    }
                                }
                                Err(e) => {
                                    log::error!("Failed to delete pin: {}", e);
                                    toast.error(
                                        "Error".to_string(),
                                        ToastOptions::new()
                                            .description("Failed to delete pin")
                                            .duration(Duration::from_secs(2))
                                            .permanent(false),
                                    );
                                    is_deleting.set(false);
                                }
                            }
                        });
                    }),
                }
            }
        }
        if on_pin_to_board.is_none() && *show_pin_to_board_modal.read() {
            PinToBoardModal {
                reference: pin_for_modal.reference.clone(),
                content_type: pin_for_modal.content_type(),
                title: pin_for_modal.title.clone(),
                image: pin_for_modal.image.clone(),
                geo: pin_for_modal.geo,
                on_close: move |_| show_pin_to_board_modal.set(false),
            }
        }
        if *show_report_modal.read() {
            ReportModal {
                event_id: pin_for_report.event_id.clone(),
                author_pubkey: author_pubkey.clone(),
                on_close: move |_| show_report_modal.set(false),
            }
        }
    }
}
