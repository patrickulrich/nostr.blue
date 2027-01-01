//! Content Menu Component
//! A reusable dropdown menu for Wiki, Recipe, Publication, and other content types
//! Similar to NoteMenu but designed for addressable events with naddr
use crate::components::{ActionMenuPanel, ActionMenuTrigger};
use crate::hooks::{use_follow_action, FollowMenuItem};
use crate::components::board::item_selector::PinToBoardModal;
use crate::components::{AddToListModal, ReportModal};
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::stores::pin_boards_store::{PinContentType, PinReference};
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::nips::nip19::{FromBech32, Nip19Coordinate, ToBech32};
use nostrblue_protocol::attestations::AssertionRef;
use std::time::Duration;
/// Content type for the menu - determines labels and behavior
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ContentMenuType {
    Article,
    #[cfg(feature = "marketplace")]
    Product,
    #[cfg(feature = "places")]
    Place,
    Wiki,
    Recipe,
    Publication,
    Citation,
}
impl ContentMenuType {
    /// Get display name for this content type
    pub fn display_name(&self) -> &'static str {
        match self {
            ContentMenuType::Article => "article",
            #[cfg(feature = "marketplace")]
            ContentMenuType::Product => "product",
            #[cfg(feature = "places")]
            ContentMenuType::Place => "place",
            ContentMenuType::Wiki => "wiki page",
            ContentMenuType::Recipe => "recipe",
            ContentMenuType::Publication => "publication",
            ContentMenuType::Citation => "citation",
        }
    }
    /// Convert to PinContentType for pin board integration
    pub fn to_pin_content_type(self) -> Option<PinContentType> {
        match self {
            ContentMenuType::Article => Some(PinContentType::Article),
            #[cfg(feature = "marketplace")]
            ContentMenuType::Product => Some(PinContentType::Product),
            #[cfg(feature = "places")]
            ContentMenuType::Place => Some(PinContentType::Location),
            ContentMenuType::Wiki => Some(PinContentType::Wiki),
            ContentMenuType::Recipe => Some(PinContentType::Recipe),
            ContentMenuType::Publication => Some(PinContentType::Publication),
            ContentMenuType::Citation => Some(PinContentType::Article),
        }
    }
    /// Default Nostr event kind associated with this content type, when unambiguous.
    pub fn default_kind(self) -> Option<u16> {
        match self {
            ContentMenuType::Article | ContentMenuType::Recipe => Some(30023),
            #[cfg(feature = "marketplace")]
            ContentMenuType::Product => Some(30402),
            #[cfg(feature = "places")]
            ContentMenuType::Place => Some(37515),
            ContentMenuType::Wiki => Some(30818),
            ContentMenuType::Publication => Some(30040),
            ContentMenuType::Citation => None,
        }
    }
}
#[derive(Props, Clone, PartialEq)]
pub struct ContentMenuProps {
    /// Type of content (Article, Product, Wiki, Recipe, Publication, etc.)
    pub content_type: ContentMenuType,
    /// Public key of the content author (hex)
    pub author_pubkey: String,
    /// NIP-19 naddr for addressable events
    pub naddr: String,
    /// Optional event ID (hex) for non-addressable or as fallback
    #[props(default)]
    pub event_id: Option<String>,
    /// Optional title of the content (for pin board display)
    #[props(default)]
    pub title: Option<String>,
    /// Optional explicit assertion reference for attestations; derived from
    /// `naddr` or `event_id` when omitted.
    #[props(default)]
    pub assertion_ref: Option<AssertionRef>,
}
#[component]
pub fn ContentMenu(props: ContentMenuProps) -> Element {
    let mut is_open = use_signal(|| false);
    let mut show_report_modal = use_signal(|| false);
    let mut show_add_to_list_modal = use_signal(|| false);
    let mut show_pin_to_board_modal = use_signal(|| false);
    let mut show_attest_modal = use_signal(|| false);
    let mut show_request_attestation_modal = use_signal(|| false);
    let mut show_inspect_proofs_modal = use_signal(|| false);
    let mut inspect_records = use_signal(Vec::<crate::stores::social::attestation_store::AttestationRecord>::new);
    let toast = consume_toast();
    let content_type = props.content_type;
    let pin_content_type = content_type.to_pin_content_type();
    let author_pubkey = props.author_pubkey.clone();
    let follow = use_follow_action(author_pubkey.clone());
    let author_pubkey_block = author_pubkey.clone();
    let author_pubkey_modal = author_pubkey.clone();
    let author_pubkey_modal_list = author_pubkey.clone();
    let naddr = props.naddr.clone();
    let event_id_hex = props.event_id.clone().unwrap_or_default();
    let clean_naddr: String = if naddr.to_ascii_lowercase().starts_with("nostr:") {
        naddr
            .split_once(':')
            .map(|(_, rest)| rest)
            .unwrap_or(&naddr)
            .to_string()
    } else {
        naddr.clone()
    };
    let resolved_assertion_ref = props.assertion_ref.clone().or_else(|| {
        if !clean_naddr.is_empty()
            && let Ok(coord) = Nip19Coordinate::from_bech32(&clean_naddr)
        {
            return Some(AssertionRef::Address(format!(
                "{}:{}:{}",
                coord.coordinate.kind.as_u16(),
                coord.coordinate.public_key.to_hex(),
                coord.coordinate.identifier
            )));
        }
        if !event_id_hex.is_empty() {
            return Some(AssertionRef::EventId(event_id_hex.clone()));
        }
        None
    });
    let resolved_target_kind: Option<u16> = (!clean_naddr.is_empty())
        .then(|| Nip19Coordinate::from_bech32(&clean_naddr).ok())
        .flatten()
        .map(|coord| coord.coordinate.kind.as_u16())
        .or_else(|| {
            resolved_assertion_ref.as_ref().and_then(|aref| match aref {
                AssertionRef::Address(addr) => addr.split(':').next()?.parse::<u16>().ok(),
                _ => None,
            })
        })
        .or_else(|| content_type.default_kind());
    let clean_naddr_copy = clean_naddr.clone();
    let has_copyable_link = !clean_naddr.is_empty() || !event_id_hex.is_empty();
    let event_id_hex_copy = event_id_hex.clone();
    let content_name = content_type.display_name();
    let pin_title = props
        .title
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| content_name.to_string());
    rsx! {
        div { class: "relative",
            ActionMenuTrigger {
                label: "Content actions".to_string(),
                is_open,
            }
            if *is_open.read() {
                ActionMenuPanel {
                    label: "Content actions".to_string(),
                    is_open,
                    FollowMenuItem { follow, who: "author", is_open }
                    if !event_id_hex.is_empty() {
                        button {
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                show_add_to_list_modal.set(true);
                                is_open.set(false);
                            },
                            span { class: "text-sm", "Add to list" }
                        }
                    }
                    if *HAS_SIGNER.read() && pin_content_type.is_some() {
                        button {
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                show_pin_to_board_modal.set(true);
                                is_open.set(false);
                            },
                            span { class: "text-sm", "Pin to Board" }
                        }
                    }
                    if resolved_assertion_ref.is_some() {
                        button {
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            onclick: {
                                let aref_opt = resolved_assertion_ref.clone();
                                move |e: MouseEvent| {
                                    e.stop_propagation();
                                    is_open.set(false);
                                    show_inspect_proofs_modal.set(true);
                                    if let Some(aref) = aref_opt.clone() {
                                        spawn(async move {
                                            if let Ok(recs) =
                                                crate::stores::social::attestation_store::fetch_attestations_for_ref(&aref).await
                                            {
                                                inspect_records.set(recs);
                                            }
                                        });
                                    }
                                }
                            },
                            span { class: "text-sm", "Inspect Proofs…" }
                        }
                    }
                    if *HAS_SIGNER.read() && resolved_assertion_ref.is_some() {
                        button {
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                show_attest_modal.set(true);
                                is_open.set(false);
                            },
                            span { class: "text-sm", "Attest…" }
                        }
                        button {
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                show_request_attestation_modal.set(true);
                                is_open.set(false);
                            },
                            span { class: "text-sm", "Request Attestation…" }
                        }
                        if !event_id_hex.is_empty() {
                            button {
                                class: crate::components::action_menu::MENU_ITEM_CLASS,
                                "role": "menuitem",
                                onclick: {
                                    let eid = event_id_hex.clone();
                                    let toast_api = toast;
                                    move |e: MouseEvent| {
                                        e.stop_propagation();
                                        is_open.set(false);
                                        let eid = eid.clone();
                                        spawn(async move {
                                            match crate::stores::social::ots_store::stamp_event_with_ots(
                                                &eid,
                                                resolved_target_kind,
                                            )
                                            .await
                                            {
                                                Ok(crate::stores::social::ots_store::OtsVerdict::Verified {
                                                    block_height,
                                                    ..
                                                }) => toast_api.success(
                                                    "Bitcoin timestamp verified".to_string(),
                                                    ToastOptions::new()
                                                        .description(format!(
                                                            "NIP-03 proof published (BTC #{block_height})"
                                                        ))
                                                        .duration(Duration::from_secs(4))
                                                        .permanent(false),
                                                ),
                                                Ok(crate::stores::social::ots_store::OtsVerdict::Pending { .. }) => {
                                                    toast_api.success(
                                                        "Timestamp queued".to_string(),
                                                        ToastOptions::new()
                                                            .description("Saved locally; NIP-03 kind 1040 will publish once confirmed on Bitcoin")
                                                            .duration(Duration::from_secs(4))
                                                            .permanent(false),
                                                    );
                                                }
                                                Ok(_) => toast_api.success(
                                                    "Timestamp submitted".to_string(),
                                                    ToastOptions::new()
                                                        .description("OpenTimestamps status updated")
                                                        .duration(Duration::from_secs(3))
                                                        .permanent(false),
                                                ),
                                                Err(err) => toast_api.error(
                                                    "OTS stamp failed".to_string(),
                                                    ToastOptions::new()
                                                        .description(err)
                                                        .duration(Duration::from_secs(3))
                                                        .permanent(false),
                                                ),
                                            }
                                        });
                                    }
                                },
                                span { class: "text-sm", "Timestamp with OTS" }
                            }
                        }
                    }
                    if has_copyable_link {
                        button {
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                is_open.set(false);
                                let naddr_to_copy = clean_naddr_copy.clone();
                                let event_id_fallback = event_id_hex_copy.clone();
                                let toast_api = toast;
                                let nostr_uri = if !naddr_to_copy.is_empty() {
                                    format!("nostr:{}", naddr_to_copy)
                                } else if !event_id_fallback.is_empty() {
                                    match nostr::event::EventId::from_hex(&event_id_fallback) {
                                        Ok(eid) => {
                                            match eid.to_bech32() {
                                                Ok(bech32) => format!("nostr:{}", bech32),
                                                Err(e) => {
                                                    log::error!("Failed to encode event ID to bech32: {}", e);
                                                    toast_api
                                                        .error(
                                                            "Failed to copy link".to_string(),
                                                            ToastOptions::new()
                                                                .description("Could not encode event ID".to_string())
                                                                .duration(Duration::from_secs(2))
                                                                .permanent(false),
                                                        );
                                                    return;
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            log::error!("Failed to parse event ID {}: {}", event_id_fallback, e);
                                            toast_api
                                                .error(
                                                    "Failed to copy link".to_string(),
                                                    ToastOptions::new()
                                                        .description("Could not parse event ID".to_string())
                                                        .duration(Duration::from_secs(2))
                                                        .permanent(false),
                                                );
                                            return;
                                        }
                                    }
                                } else {
                                    return;
                                };
                                spawn(async move {
                                    match crate::platform::clipboard::copy_to_clipboard(&nostr_uri).await {
                                        Ok(()) => {
                                            toast_api
                                                .success(
                                                    "Copied!".to_string(),
                                                    ToastOptions::new()
                                                        .description(
                                                            format!("Link to {} copied to clipboard", content_name),
                                                        )
                                                        .duration(Duration::from_secs(2))
                                                        .permanent(false),
                                                );
                                        }
                                        Err(e) => {
                                            log::error!("Failed to copy clipboard for {}: {:?}", content_name, e);
                                            toast_api
                                                .error(
                                                    "Failed to copy".to_string(),
                                                    ToastOptions::new()
                                                        .description("Could not access clipboard".to_string())
                                                        .duration(Duration::from_secs(2))
                                                        .permanent(false),
                                                );
                                        }
                                    }
                                });
                            },
                            span { class: "text-sm", "Copy link" }
                        }
                    }
                    div { class: "h-px bg-border my-1" }
                    if *HAS_SIGNER.read() {
                        button {
                            class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-muted-foreground",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                is_open.set(false);
                                let pubkey = author_pubkey_block.clone();
                                let toast = toast;
                                spawn(async move {
                                    match nostr_client::block_user(pubkey).await {
                                        Ok(_) => {
                                            log::info!("User blocked successfully");
                                            toast.success("User blocked".to_string(), ToastOptions::new());
                                        }
                                        Err(e) => {
                                            log::error!("Failed to block user: {}", e);
                                            toast
                                                .error(
                                                    format!("Failed to block user: {}", e),
                                                    ToastOptions::new(),
                                                );
                                        }
                                    }
                                });
                            },
                            span { class: "text-sm", "Block author" }
                        }
                    }
                    if !event_id_hex.is_empty() {
                        button {
                            class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-red-500 hover:text-red-600",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                show_report_modal.set(true);
                                is_open.set(false);
                            },
                            span { class: "text-sm", "Report {content_name}" }
                        }
                    }
                }
            }
        }
        if *show_report_modal.read() {
            ReportModal {
                event_id: event_id_hex.clone(),
                author_pubkey: author_pubkey_modal.clone(),
                on_close: move |_| {
                    show_report_modal.set(false);
                },
            }
        }
        if *show_add_to_list_modal.read() {
            AddToListModal {
                event_id: event_id_hex.clone(),
                author_pubkey: author_pubkey_modal_list.clone(),
                on_close: move |_| show_add_to_list_modal.set(false),
            }
        }
        if *show_pin_to_board_modal.read()
            && let Some(pin_ct) = pin_content_type
        {
            PinToBoardModal {
                reference: PinReference::Coordinate {
                    address: clean_naddr.clone(),
                    relay_hint: None,
                },
                content_type: pin_ct,
                title: Some(pin_title.clone()),
                on_close: move |_| show_pin_to_board_modal.set(false),
            }
        }
        if *show_attest_modal.read()
            && let Some(ref aref) = resolved_assertion_ref
        {
            crate::components::attestations::AttestModal {
                assertion_ref: aref.clone(),
                on_close: move |_| show_attest_modal.set(false),
            }
        }
        if *show_request_attestation_modal.read()
            && let Some(ref aref) = resolved_assertion_ref
        {
            crate::components::attestations::RequestAttestationModal {
                assertion_ref: aref.clone(),
                on_close: move |_| show_request_attestation_modal.set(false),
            }
        }
        if *show_inspect_proofs_modal.read()
            && let Some(ref aref) = resolved_assertion_ref
        {
            crate::components::attestations::AttestationDetailModal {
                assertion_ref: aref.clone(),
                assertion_kind: 30023,
                records: inspect_records.read().clone(),
                on_close: move |_| show_inspect_proofs_modal.set(false),
            }
        }
    }
}
