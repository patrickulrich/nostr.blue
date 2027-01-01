use crate::components::{ActionMenuPanel, ActionMenuTrigger};
use crate::hooks::{use_follow_action, FollowMenuItem};
use crate::components::board::item_selector::PinToBoardModal;
use crate::components::edit_post::EditPostView;
use crate::components::icons::MoreHorizontalIcon;
#[cfg(feature = "ai_chat")]
use crate::components::icons::SparklesIcon;
use crate::components::{AddToListModal, ConfirmModal, ReportModal};
#[cfg(feature = "ai_chat")]
use crate::routes::Route;
#[cfg(feature = "ai_chat")]
use crate::stores::ai_chat_seed_store::{
    open_quick_ai, AiContextKind, AiContextPayload, AiQuickPrompt,
};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::pin_boards_store::{PinContentType, PinReference};
use crate::stores::pinned_notes;
use crate::stores::ui::i18n::tr;
use crate::stores::{auth_store, nostr_client, relay};
use crate::platform::clipboard::copy_to_clipboard;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
#[cfg(feature = "ai_chat")]
use nostr::nips::nip19::ToBech32;
use nostr_sdk::prelude::*;
use std::sync::Arc;
use std::time::Duration;
use crate::components::{ShareModal, ShareTarget};

#[cfg(feature = "ai_chat")]
const NOTE_AI_CONTENT_CHAR_LIMIT: usize = 2_000;

#[cfg(feature = "ai_chat")]
fn format_note_context_for_ai(event: &nostr::event::Event) -> String {
    let author = event
        .pubkey
        .to_bech32()
        .unwrap_or_else(|_| event.pubkey.to_string());
    let event_id = event
        .id
        .to_bech32()
        .unwrap_or_else(|_| event.id.to_string());
    let content = if event.content.trim().is_empty() {
        "(no content)".to_string()
    } else {
        event
            .content
            .chars()
            .take(NOTE_AI_CONTENT_CHAR_LIMIT)
            .collect()
    };

    format!(
        "Note for discussion\nAuthor: {author}\nCreated: {}\nEvent ID: {event_id}\n\nContent:\n{content}\n\nYou have nostr tools available. Use get_profile to learn about the author, get_interaction_counts to see replies/likes/zaps for this note, get_contact_list to see who the author follows, and other tools to provide richer context.",
        crate::utils::time::to_human_datetime(event.created_at)
    )
}

#[cfg(feature = "ai_chat")]
fn build_note_ai_payload(event: &nostr::event::Event) -> AiContextPayload {
    let author_hex = event.pubkey.to_hex();
    let cached_profile = crate::stores::profiles::get_cached_profile(&author_hex);
    let author_name = cached_profile
        .as_ref()
        .and_then(|p| {
            p.display_name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| p.name.as_deref().filter(|s| !s.trim().is_empty()))
        })
        .map(String::from)
        .unwrap_or_else(|| crate::utils::format::format_npub_short(&author_hex));
    let human_time = crate::utils::time::to_human_datetime(event.created_at);
    let short_npub = crate::utils::format::format_npub_short(&author_hex);

    let trimmed = event.content.trim();
    let excerpt = if trimmed.is_empty() {
        "(No text content)".to_string()
    } else if trimmed.chars().count() > 280 {
        let s: String = trimmed.chars().take(280).collect();
        format!("{s}…")
    } else {
        trimmed.to_string()
    };

    let mut system_context = format_note_context_for_ai(event);
    let reply_refs: Vec<String> = event
        .tags
        .iter()
        .filter_map(|tag| {
            let slice = tag.as_slice();
            if slice.len() >= 2 && (slice[0] == "e" || slice[0] == "q") {
                Some(format!("{}:{}", slice[0], slice[1]))
            } else {
                None
            }
        })
        .take(5)
        .collect();
    if !reply_refs.is_empty() {
        system_context.push_str("\n\nReferenced thread/quote tags: ");
        system_context.push_str(&reply_refs.join(", "));
    }

    let note_id = event
        .id
        .to_bech32()
        .unwrap_or_else(|_| event.id.to_hex());

    AiContextPayload {
        kind: AiContextKind::Note,
        title: format!("Note by {author_name}"),
        subtitle: Some(format!("{short_npub} · {human_time}")),
        excerpt,
        system_context,
        source_route: Some(Route::Note {
            note_id,
            from_voice: None,
        }),
        suggested_prompts: vec![
            AiQuickPrompt::new(
                "Explain",
                "Explain this Nostr note and any references or terminology clearly.",
            ),
            AiQuickPrompt::new(
                "Summarize",
                "Summarize the key point and context of this note concisely.",
            ),
            AiQuickPrompt::new(
                "Fact-check",
                "Check the factual claims made in this note and note any caveats.",
            ),
            AiQuickPrompt::new(
                "Draft reply",
                "Draft two thoughtful, concise reply options to this note.",
            ),
        ],
        auto_prompt: None,
    }
}

/// Mounted lazily ONLY when [`NoteMenu`] is opened so closed cards never run
/// `use_follow_action` effects or subscribe to contact-list updates.
#[component]
fn LazyFollowMenuItem(author_pubkey: String, is_open: Signal<bool>) -> Element {
    let follow = use_follow_action(author_pubkey);
    rsx! {
        FollowMenuItem { follow, who: "user", is_open }
    }
}

/// Single active modal state for [`NoteMenu`], replacing 10 mutually exclusive
/// boolean signals + idle `inspect_records` signal per mounted card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum NoteMenuModal {
    #[default]
    None,
    Report,
    Share,
    AddToList,
    PinToBoard,
    Edit,
    ProposeEdit,
    Attest,
    RequestAttestation,
    InspectProofs,
    DeleteConfirm,
}

/// Mounted lazily ONLY when `NoteMenuModal::InspectProofs` is open so closed
/// cards never allocate `inspect_records` state.
#[component]
fn LazyInspectProofsModal(event: Arc<nostr::event::Event>, on_close: EventHandler<()>) -> Element {
    let mut inspect_records =
        use_signal(Vec::<crate::stores::social::attestation_store::AttestationRecord>::new);
    let assertion_ref = nostrblue_protocol::attestations::assertion_ref_for_event(event.as_ref());
    let assertion_kind = event.kind.as_u16();
    let aref_for_fetch = assertion_ref.clone();
    use_effect(move || {
        let aref = aref_for_fetch.clone();
        spawn(async move {
            if let Ok(recs) =
                crate::stores::social::attestation_store::fetch_attestations_for_ref(&aref).await
            {
                inspect_records.set(recs);
            }
        });
    });
    rsx! {
        crate::components::attestations::AttestationDetailModal {
            assertion_ref,
            assertion_kind,
            records: inspect_records.read().clone(),
            on_close,
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct NoteMenuProps {
    /// Public key of the note author
    pub author_pubkey: String,
    /// Event ID of the note
    pub event_id: String,
    /// Full signed event for manual rebroadcasting (Arc-shared to avoid cloning per render)
    #[props(into)]
    pub event: Arc<nostr::event::Event>,
}
#[component]
pub fn NoteMenu(props: NoteMenuProps) -> Element {
    let mut is_open = use_signal(|| false);
    let mut active_modal = use_signal(NoteMenuModal::default);
    let mut is_updating_pin = use_signal(|| false);
    let mut is_broadcasting = use_signal(|| false);
    let mut is_deleting = use_signal(|| false);
    let toast = consume_toast();
    let author_pubkey = props.author_pubkey.clone();
    let event_id = props.event_id.clone();
    let event = Arc::clone(&props.event);
    let parsed_author = PublicKey::parse(&props.author_pubkey).ok();
    let parsed_event_id = crate::utils::nips::nip19::parse_event_id(&props.event_id)
        .map(|parsed| parsed.event_id);
    let identities_match = parsed_author == Some(event.pubkey) && parsed_event_id == Some(event.id);
    if !identities_match {
        log::error!(
            "NoteMenu identity mismatch: props=({}, {}), event=({}, {})",
            props.author_pubkey,
            props.event_id,
            event.pubkey,
            event.id
        );
        return rsx! {
            div { class: "relative",
                button {
                    class: "p-2 rounded-full text-muted-foreground/50 cursor-not-allowed",
                    disabled: true,
                    title: "Note actions unavailable due to mismatched event identity",
                    MoreHorizontalIcon { class: "h-5 w-5".to_string(), filled: false }
                }
            }
        };
    }
    let author_pubkey_block = author_pubkey.clone();
    let author_pubkey_modal = author_pubkey.clone();
    let author_pubkey_modal_list = author_pubkey.clone();
    let event_id_list = event_id.clone();
    let event_id_mute = event_id.clone();
    let event_id_report = event_id.clone();
    let event_id_modal_report = event_id.clone();
    let event_id_modal_list = event_id.clone();
    let event_id_copy = event_id.clone();
    let event_content_copy = Arc::clone(&event);
    let event_share = Arc::clone(&event);
    // BUD-09: hashes extracted once, used by the report modal below.
    let event_for_report = Arc::clone(&event);
    let event_nevent_copy = Arc::clone(&event);
    let event_id_pin = event_id.clone();
    let event_id_pin_board = event_id.clone();
    let event_broadcast = Arc::clone(&event);
    let event_edit = Arc::clone(&event);
    let event_id_edit = event_id.clone();
    let event_id_share = event_id.clone();
    let event_attest = Arc::clone(&event);
    let event_request_attest = Arc::clone(&event);
    let event_kind_delete = event.kind.as_u16();
    let event_id_delete = event_id.clone();
    let is_own_note = auth_store::get_pubkey()
        .and_then(|pubkey| PublicKey::parse(&pubkey).ok())
        .map(|pubkey| pubkey == event.pubkey)
        .unwrap_or(false);
    rsx! {
        div { class: "relative",
            ActionMenuTrigger {
                label: "Note actions".to_string(),
                is_open,
            }
            if *is_open.read() {
                {
                    let currently_pinned = pinned_notes::is_pinned_tracked(&event_id_pin);
                    rsx! {
                ActionMenuPanel {
                    label: "Note actions".to_string(),
                    is_open,
                    LazyFollowMenuItem { author_pubkey: author_pubkey.clone(), is_open }
                    if *HAS_SIGNER.read() {
                        button {
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                log::info!("Add to list: {}", event_id_list);
                                active_modal.set(NoteMenuModal::AddToList);
                                is_open.set(false);
                            },
                            span { class: "text-sm", "Add to list" }
                        }
                        button {
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                active_modal.set(NoteMenuModal::PinToBoard);
                                is_open.set(false);
                            },
                            span { class: "text-sm", "Pin to Board" }
                        }
                        button {
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                is_open.set(false);
                                active_modal.set(NoteMenuModal::InspectProofs);
                            },
                            span { class: "text-sm", "Inspect Proofs…" }
                        }
                        button {
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                active_modal.set(NoteMenuModal::Attest);
                                is_open.set(false);
                            },
                            span { class: "text-sm", "Attest…" }
                        }
                        button {
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                active_modal.set(NoteMenuModal::RequestAttestation);
                                is_open.set(false);
                            },
                            span { class: "text-sm", "Request Attestation…" }
                        }
                        button {
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            onclick: {
                                let eid = event_attest.id.to_hex();
                                let kind_u16 = event_attest.kind.as_u16();
                                let toast_api = toast;
                                move |e: MouseEvent| {
                                    e.stop_propagation();
                                    is_open.set(false);
                                    let eid = eid.clone();
                                    spawn(async move {
                                        match crate::stores::social::ots_store::stamp_event_with_ots(&eid, Some(kind_u16)).await {
                                            Ok(_) => toast_api.success(
                                                "Timestamp submitted".to_string(),
                                                ToastOptions::new()
                                                    .description("NIP-03 OpenTimestamps proof published")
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
                    button {
                        class: crate::components::action_menu::MENU_ITEM_CLASS,
                        "role": "menuitem",
                        onclick: {
                            let eid = event_attest.id.to_hex();
                            let toast_api = toast;
                            move |e: MouseEvent| {
                                e.stop_propagation();
                                is_open.set(false);
                                let eid = eid.clone();
                                spawn(async move {
                                    match crate::stores::social::ots_store::verify_ots_for_target(&eid, true).await {
                                        crate::stores::social::ots_store::OtsVerdict::Verified { block_height, .. } => {
                                            toast_api.success(
                                                format!("Verified in BTC block #{block_height}"),
                                                ToastOptions::new()
                                                    .description("NIP-03 OpenTimestamps proof confirmed")
                                                    .duration(Duration::from_secs(3))
                                                    .permanent(false),
                                            );
                                        }
                                        crate::stores::social::ots_store::OtsVerdict::Pending { .. } => {
                                            toast_api.info(
                                                "OTS proof pending".to_string(),
                                                ToastOptions::new()
                                                    .description("Submitted to calendar; awaiting Bitcoin confirmation")
                                                    .duration(Duration::from_secs(3))
                                                    .permanent(false),
                                            );
                                        }
                                        crate::stores::social::ots_store::OtsVerdict::NotStamped => {
                                            toast_api.info(
                                                "No OTS timestamp found".to_string(),
                                                ToastOptions::new()
                                                    .description("No kind:1040 proof exists for this note yet")
                                                    .duration(Duration::from_secs(3))
                                                    .permanent(false),
                                            );
                                        }
                                        crate::stores::social::ots_store::OtsVerdict::Invalid(msg) => {
                                            toast_api.error(
                                                "Invalid OTS proof".to_string(),
                                                ToastOptions::new()
                                                    .description(msg)
                                                    .duration(Duration::from_secs(3))
                                                    .permanent(false),
                                            );
                                        }
                                        crate::stores::social::ots_store::OtsVerdict::NetworkError { message, .. } => {
                                            toast_api.error(
                                                "OTS verification failed".to_string(),
                                                ToastOptions::new()
                                                    .description(message)
                                                    .duration(Duration::from_secs(3))
                                                    .permanent(false),
                                            );
                                        }
                                    }
                                });
                            }
                        },
                        span { class: "text-sm", "Verify OTS Timestamp" }
                    }
                    button {
                        class: crate::components::action_menu::MENU_ITEM_CLASS,
                        "role": "menuitem",
                        disabled: !*HAS_SIGNER.read() || *is_updating_pin.read(),
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            if !*HAS_SIGNER.read() {
                                log::warn!("Cannot pin/unpin note: No signer connected");
                                return;
                            }
                            let eid = event_id_pin.clone();
                            let toast_api = toast;
                            is_updating_pin.set(true);
                            is_open.set(false);
                            crate::platform::spawn::spawn_forever_catch_unwind(
                                "note_menu_toggle_pin",
                                async move {
                                    let result = if currently_pinned {
                                        pinned_notes::unpin_event(eid.clone()).await
                                    } else {
                                        pinned_notes::pin_event(eid.clone()).await
                                    };
                                    match result {
                                        Ok(_) => {
                                            log::info!(
                                                "{} note: {}",
                                                if currently_pinned { "Unpinned" } else { "Pinned" },
                                                eid
                                            );
                                        }
                                        Err(e) => {
                                            let action = if currently_pinned { "unpin" } else { "pin" };
                                            log::error!("Failed to {} note: {}", action, e);
                                            toast_api
                                                .error(
                                                    format!("Failed to {} note", action),
                                                    ToastOptions::new()
                                                        .duration(Duration::from_secs(3))
                                                        .permanent(false),
                                                );
                                        }
                                    }
                                    if let Ok(mut s) = is_updating_pin.try_write() {
                                        *s = false;
                                    }
                                },
                            );
                        },
                        span { class: "text-sm",
                            {
                                if *is_updating_pin.read() {
                                    if currently_pinned { "Unpinning..." } else { "Pinning..." }
                                } else if currently_pinned {
                                    "Unpin note"
                                } else {
                                    "Pin to profile"
                                }
                            }
                        }
                    }
                    button {
                        class: crate::components::action_menu::MENU_ITEM_CLASS,
                        "role": "menuitem",
                        title: "{tr(\"common.copy\")}",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            is_open.set(false);
                            let event_id = event_id_copy.clone();
                            let toast_api = toast;
                            let copied_title = format!("{}!", tr("common.copied"));
                            let error_title = tr("common.error");
                            let event_for_nevent = event_nevent_copy.clone();
                            let event_id_parsed = crate::utils::nips::nip19::parse_event_id(&event_id)
                                .map(|parsed| parsed.event_id);
                            if let Some(eid) = event_id_parsed {
                                // nevent (author + kind + relay hints) so receiving
                                // clients can resolve the note without a lookup;
                                // falls back to note1/hex inside the helper.
                                let nevent = crate::utils::nips::nip19_urls::note_route_id_with_kind(
                                    &eid.to_hex(),
                                    Some(&event_for_nevent.pubkey.to_hex()),
                                    Some(event_for_nevent.kind),
                                );
                                let note_uri = format!("nostr:{}", nevent);
                                spawn(async move {
                                    match copy_to_clipboard(&note_uri).await {
                                        Ok(_) => {
                                            toast_api
                                                .success(
                                                    copied_title,
                                                    ToastOptions::new()
                                                        .description("Note ID (nevent) copied to clipboard")
                                                        .duration(Duration::from_secs(2))
                                                        .permanent(false),
                                                );
                                        }
                                        Err(_) => {
                                            toast_api
                                                .error(
                                                    error_title,
                                                    ToastOptions::new()
                                                        .description("Failed to copy to clipboard")
                                                        .duration(Duration::from_secs(2))
                                                        .permanent(false),
                                                );
                                        }
                                    }
                                });
                            } else {
                                toast_api
                                    .error(
                                        error_title,
                                        ToastOptions::new()
                                            .description("Invalid note ID format")
                                            .duration(Duration::from_secs(2))
                                            .permanent(false),
                                    );
                            }
                        },
                        span { class: "text-sm", "Copy Note ID" }
                    }
                    button {
                        class: crate::components::action_menu::MENU_ITEM_CLASS,
                        "role": "menuitem",
                        title: "{tr(\"common.copy\")}",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            is_open.set(false);
                            let content = event_content_copy.content.clone();
                            let toast_api = toast;
                            let copied_title = format!("{}!", tr("common.copied"));
                            let error_title = tr("common.error");
                            spawn(async move {
                                match copy_to_clipboard(&content).await {
                                    Ok(_) => {
                                        toast_api
                                            .success(
                                                copied_title,
                                                ToastOptions::new()
                                                    .description("Note content copied to clipboard")
                                                    .duration(Duration::from_secs(2))
                                                    .permanent(false),
                                            );
                                    }
                                    Err(_) => {
                                        toast_api
                                            .error(
                                                error_title,
                                                ToastOptions::new()
                                                    .description("Failed to copy to clipboard")
                                                    .duration(Duration::from_secs(2))
                                                    .permanent(false),
                                            );
                                    }
                                }
                            });
                        },
                        span { class: "text-sm", "Copy Note" }
                    }
                    button {
                        class: crate::components::action_menu::MENU_ITEM_CLASS,
                        "role": "menuitem",
                        title: "{tr(\"common.share\")}",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            active_modal.set(NoteMenuModal::Share);
                            is_open.set(false);
                        },
                        span { class: "text-sm", "{tr(\"social.share_note\")}" }
                    }
                    {
                        #[cfg(feature = "ai_chat")]
                        {
                            let event = Arc::clone(&event);
                            rsx! {
                                button {
                                    class: crate::components::action_menu::MENU_ITEM_CLASS,
                                    "role": "menuitem",
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        is_open.set(false);
                                        let payload = build_note_ai_payload(&event);
                                        open_quick_ai(payload);
                                        let author_hex = event.pubkey.to_hex();
                                        let event_id = event.id;
                                        spawn(async move {
                                            let _ = crate::stores::profiles::fetch_profile(author_hex).await;
                                            let _ = crate::services::aggregation::fetch_interaction_counts_batch(
                                                vec![event_id],
                                                std::time::Duration::from_secs(5),
                                            )
                                            .await;
                                        });
                                    },
                                    SparklesIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                                    span { class: "text-sm", "Ask AI" }
                                }
                            }
                        }
                        #[cfg(not(feature = "ai_chat"))]
                        {
                            rsx! {}
                        }
                    }
                     if is_own_note {
                        button {
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            disabled: *is_broadcasting.read(),
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                if *is_broadcasting.read() {
                                    return;
                                }
                                let toast_api = toast;
                                let mut relay_urls = relay::get_write_relays();
                                relay_urls.extend(relay::BROADCAST_RELAYS.read().clone());
                                relay_urls.retain(|url| !relay::is_relay_blocked(url));
                                let mut seen = std::collections::HashSet::new();
                                relay_urls.retain(|url| seen.insert(url.trim_end_matches('/').to_string()));
                                if relay_urls.is_empty() {
                                    is_open.set(false);
                                    toast_api.warning(
                                        "No relays configured".to_string(),
                                        ToastOptions::new()
                                            .description("Add write relays or broadcast relays in Settings")
                                            .duration(Duration::from_secs(3))
                                            .permanent(false),
                                    );
                                    return;
                                }
                                let event = (*event_broadcast).clone();
                                is_broadcasting.set(true);
                                is_open.set(false);
                                crate::platform::spawn::spawn_forever_catch_unwind(
                                    "note_menu_broadcast",
                                    async move {
                                        match nostr_client::broadcast_presigned_event(event, relay_urls).await {
                                            Ok(result) => {
                                                if result.is_success() {
                                                    toast_api.success(
                                                        "Broadcast queued".to_string(),
                                                        ToastOptions::new()
                                                            .duration(Duration::from_secs(3))
                                                            .permanent(false),
                                                    );
                                                } else {
                                                    toast_api.error(
                                                        "Broadcast failed".to_string(),
                                                        ToastOptions::new()
                                                            .duration(Duration::from_secs(3))
                                                            .permanent(false),
                                                    );
                                                }
                                            }
                                            Err(e) => {
                                                toast_api.error(
                                                    "Broadcast failed".to_string(),
                                                    ToastOptions::new()
                                                        .description(e)
                                                        .duration(Duration::from_secs(3))
                                                        .permanent(false),
                                                );
                                            }
                                        }
                                        if let Ok(mut s) = is_broadcasting.try_write() {
                                            *s = false;
                                        }
                                    },
                                );
                            },
                            span { class: "text-sm",
                                if *is_broadcasting.read() {
                                    "Broadcasting..."
                                } else {
                                    "Broadcast"
                                }
                            }
                        }
                    }
                    if *HAS_SIGNER.read() {
                        div { class: "h-px bg-border my-1" }
                        if is_own_note && matches!(event.kind, Kind::TextNote | Kind::Comment) {
                            button {
                                class: crate::components::action_menu::MENU_ITEM_CLASS,
                                "role": "menuitem",
                                title: "{tr(\"common.edit\")}",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    active_modal.set(NoteMenuModal::Edit);
                                    is_open.set(false);
                                },
                                span { class: "text-sm", "{tr(\"social.edit_note\")}" }
                            }
                        }
                        if is_own_note && matches!(event.kind, Kind::TextNote | Kind::Comment) {
                            button {
                                class: crate::components::action_menu::MENU_ITEM_CLASS,
                                "role": "menuitem",
                                disabled: *is_deleting.read(),
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    active_modal.set(NoteMenuModal::DeleteConfirm);
                                    is_open.set(false);
                                },
                                span { class: "text-sm",
                                    if *is_deleting.read() { "Deleting..." } else { "Delete Note" }
                                }
                            }
                        }
                        if !is_own_note && matches!(event.kind, Kind::TextNote | Kind::Comment) {
                            button {
                                class: crate::components::action_menu::MENU_ITEM_CLASS,
                                "role": "menuitem",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    active_modal.set(NoteMenuModal::ProposeEdit);
                                    is_open.set(false);
                                },
                                span { class: "text-sm", "Propose an Edit" }
                            }
                        }
                        button {
                            class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-muted-foreground",
                            "role": "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                log::info!("Mute post: {}", event_id_mute);
                                is_open.set(false);
                                let event_id = event_id_mute.clone();
                                let toast_api = toast;
                                crate::platform::spawn::spawn_forever_catch_unwind(
                                    "note_menu_mute_post",
                                    async move {
                                        match nostr_client::mute_post(event_id).await {
                                            Ok(_) => {
                                                log::info!("Post muted successfully");
                                                toast_api.success(
                                                    "Post muted".to_string(),
                                                    ToastOptions::new()
                                                        .duration(Duration::from_secs(2))
                                                        .permanent(false),
                                                );
                                            }
                                            Err(e) => {
                                                log::error!("Failed to mute post: {}", e);
                                                toast_api.error(
                                                    "Failed to mute post".to_string(),
                                                    ToastOptions::new()
                                                        .description(e)
                                                        .duration(Duration::from_secs(3))
                                                        .permanent(false),
                                                );
                                            }
                                        }
                                    },
                                );
                            },
                            span { class: "text-sm", "Mute post" }
                        }
                        button {
                            class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-muted-foreground",
                            "role": "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                log::info!("Block user: {}", author_pubkey_block);
                                is_open.set(false);
                                let pubkey = author_pubkey_block.clone();
                                let toast_api = toast;
                                crate::platform::spawn::spawn_forever_catch_unwind(
                                    "note_menu_block_user",
                                    async move {
                                        match nostr_client::block_user(pubkey).await {
                                            Ok(_) => {
                                                log::info!("User blocked successfully");
                                                toast_api.success(
                                                    "User blocked".to_string(),
                                                    ToastOptions::new()
                                                        .duration(Duration::from_secs(2))
                                                        .permanent(false),
                                                );
                                            }
                                            Err(e) => {
                                                log::error!("Failed to block user: {}", e);
                                                toast_api.error(
                                                    "Failed to block user".to_string(),
                                                    ToastOptions::new()
                                                        .description(e)
                                                        .duration(Duration::from_secs(3))
                                                        .permanent(false),
                                                );
                                            }
                                        }
                                    },
                                );
                            },
                            span { class: "text-sm", "Block user" }
                        }
                        button {
                            class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-red-500 hover:text-red-600",
                            "role": "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                log::info!("Report post: {}", event_id_report);
                                active_modal.set(NoteMenuModal::Report);
                                is_open.set(false);
                            },
                            span { class: "text-sm", "Report post" }
                        }
                    }
                }
                    }
                }
            }
        }
        match *active_modal.read() {
            NoteMenuModal::None => rsx! {},
            NoteMenuModal::Report => rsx! {
                ReportModal {
                    event_id: event_id_modal_report.clone(),
                    author_pubkey: author_pubkey_modal.clone(),
                    blob_hashes: crate::stores::media::blossom_uri::extract_blob_hashes(&event_for_report),
                    on_close: move |_| active_modal.set(NoteMenuModal::None),
                }
            },
            NoteMenuModal::Share => {
                let mut share_target = ShareTarget::event(&event_share, None);
                let note_text = crate::stores::edit_cache::get_latest_edit(&event_id_share)
                    .map(|info| info.edited_content)
                    .unwrap_or_else(|| event_share.content.clone());
                if share_target.text.is_none() && !note_text.trim().is_empty() {
                    share_target.text = Some(note_text);
                }
                let author_hex = event_share.pubkey.to_hex();
                let cached_profile = crate::stores::profiles::get_cached_profile(&author_hex);
                let quote_author_name = cached_profile
                    .as_ref()
                    .and_then(|p| {
                        p.display_name
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| p.name.as_deref().filter(|s| !s.trim().is_empty()))
                    })
                    .map(String::from)
                    .unwrap_or_else(|| crate::utils::format::format_npub_short(&author_hex));
                let quote_author_handle = cached_profile
                    .as_ref()
                    .and_then(|p| {
                        p.nip05
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| p.name.as_deref().filter(|s| !s.trim().is_empty()))
                    })
                    .map(|s| {
                        if s.contains('@') {
                            s.to_string()
                        } else {
                            format!("@{s}")
                        }
                    })
                    .unwrap_or_else(|| crate::utils::format::format_npub_short(&author_hex));
                let quote_timestamp = crate::utils::time::to_human_datetime(event_share.created_at);
                rsx! {
                    ShareModal {
                        target: share_target,
                        show_qr: true,
                        quote_author_name: Some(quote_author_name),
                        quote_author_handle: Some(quote_author_handle),
                        quote_timestamp: Some(quote_timestamp),
                        on_close: move |_| active_modal.set(NoteMenuModal::None),
                    }
                }
            }
            NoteMenuModal::AddToList => rsx! {
                AddToListModal {
                    event_id: event_id_modal_list.clone(),
                    author_pubkey: author_pubkey_modal_list.clone(),
                    on_close: move |_| active_modal.set(NoteMenuModal::None),
                }
            },
            NoteMenuModal::PinToBoard => rsx! {
                PinToBoardModal {
                    reference: PinReference::Event {
                        id: event_id_pin_board.clone(),
                        relay_hint: None,
                    },
                    content_type: PinContentType::Note,
                    on_close: move |_| active_modal.set(NoteMenuModal::None),
                }
            },
            NoteMenuModal::Edit => {
                let latest_edit_content = crate::stores::edit_cache::get_latest_edit(&event_id_edit)
                    .map(|info| info.edited_content);
                rsx! {
                    EditPostView {
                        original_event: (*event_edit).clone(),
                        prefill_content: latest_edit_content,
                        on_close: move |_| active_modal.set(NoteMenuModal::None),
                        on_success: move |_| active_modal.set(NoteMenuModal::None),
                    }
                }
            }
            NoteMenuModal::ProposeEdit => {
                let latest_edit_content = crate::stores::edit_cache::get_latest_edit(&event_id_edit)
                    .map(|info| info.edited_content);
                rsx! {
                    EditPostView {
                        original_event: (*event_edit).clone(),
                        prefill_content: latest_edit_content,
                        is_proposal: true,
                        on_close: move |_| active_modal.set(NoteMenuModal::None),
                        on_success: move |_| active_modal.set(NoteMenuModal::None),
                    }
                }
            }
            NoteMenuModal::DeleteConfirm => rsx! {
                ConfirmModal {
                    title: "Delete Note?".to_string(),
                    message: "This will publish a deletion request to your relays. There is no guarantee that all relays will honor this request or that the note will be permanently removed.".to_string(),
                    confirm_text: Some(tr("common.delete")),
                    cancel_text: Some(tr("common.cancel")),
                    on_confirm: move |_| {
                        active_modal.set(NoteMenuModal::None);
                        is_deleting.set(true);
                        let event_id = event_id_delete.clone();
                        let toast_api = toast;
                        let error_title = tr("common.error");
                        crate::platform::spawn::spawn_forever_catch_unwind(
                            "note_menu_delete_note",
                            async move {
                                use nostr::nips::nip09::EventDeletionRequest;
                                use nostr::prelude::Tag;
                                let event_id_parsed = match crate::utils::nips::nip19::parse_event_id(&event_id)
                                    .map(|parsed| parsed.event_id)
                                {
                                    Some(id) => id,
                                    None => {
                                        toast_api.error(
                                            error_title,
                                            ToastOptions::new()
                                                .description("Invalid event ID".to_string())
                                                .duration(Duration::from_secs(3))
                                                .permanent(false),
                                        );
                                        if let Ok(mut s) = is_deleting.try_write() {
                                            *s = false;
                                        }
                                        return;
                                    }
                                };
                                let request = EventDeletionRequest::new().id(event_id_parsed);
                                let builder = request.into_event_builder().tag(Tag::custom(
                                    "k",
                                    vec![event_kind_delete.to_string()],
                                ));
                                match crate::stores::publish_queue::signing::sign_event_builder(builder)
                                    .await
                                {
                                    Ok(signed_event) => {
                                        // Immediately tombstone locally so the note hides across mounted feeds.
                                        crate::stores::event_cache::ingest_event(&signed_event);
                                        let write_relays: Vec<String> =
                                            crate::stores::relay::get_write_relays();
                                        crate::stores::publish_queue::enqueue(
                                            signed_event,
                                            crate::stores::publish_queue::types::QueueEventType::Other(
                                                "delete".to_string(),
                                            ),
                                            Some(write_relays),
                                            std::collections::HashMap::new(),
                                        )
                                        .await;
                                        toast_api.success(
                                            "Deletion requested".to_string(),
                                            ToastOptions::new()
                                                .description(
                                                    "A deletion request has been sent to your relays",
                                                )
                                                .duration(Duration::from_secs(3))
                                                .permanent(false),
                                        );
                                    }
                                    Err(e) => {
                                        toast_api.error(
                                            error_title,
                                            ToastOptions::new()
                                                .description(format!("Failed to sign deletion: {e}"))
                                                .duration(Duration::from_secs(3))
                                                .permanent(false),
                                        );
                                    }
                                }
                                if let Ok(mut s) = is_deleting.try_write() {
                                    *s = false;
                                }
                            },
                        );
                    },
                    on_cancel: move |_| active_modal.set(NoteMenuModal::None),
                }
            },
            NoteMenuModal::Attest => rsx! {
                crate::components::attestations::AttestModal {
                    assertion_ref: nostrblue_protocol::attestations::assertion_ref_for_event(
                        event_attest.as_ref(),
                    ),
                    on_close: move |_| active_modal.set(NoteMenuModal::None),
                }
            },
            NoteMenuModal::RequestAttestation => rsx! {
                crate::components::attestations::RequestAttestationModal {
                    assertion_ref: nostrblue_protocol::attestations::assertion_ref_for_event(
                        event_request_attest.as_ref(),
                    ),
                    on_close: move |_| active_modal.set(NoteMenuModal::None),
                }
            },
            NoteMenuModal::InspectProofs => rsx! {
                LazyInspectProofsModal {
                    event: Arc::clone(&event_attest),
                    on_close: move |_| active_modal.set(NoteMenuModal::None),
                }
            },
        }
    }
}

#[cfg(all(test, feature = "ai_chat"))]
mod tests {
    use super::{format_note_context_for_ai, NOTE_AI_CONTENT_CHAR_LIMIT};
    use nostr::prelude::{EventBuilder, FinalizeEvent, Keys, Kind, Timestamp};

    #[test]
    fn formats_note_context_for_ai_with_bech32_and_metadata() {
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::TextNote, "hello from nostr.blue")
            .custom_created_at(Timestamp::from(1_700_000_000))
            .finalize(&keys)
            .unwrap();

        let formatted = format_note_context_for_ai(&event);

        assert!(formatted.starts_with("Note for discussion\nAuthor: npub"));
        assert!(formatted.contains("\nCreated: "));
        assert!(formatted.contains("\nEvent ID: note1"));
        assert!(formatted.contains("\n\nContent:\nhello from nostr.blue"));
        assert!(formatted.contains("get_interaction_counts"));
    }

    #[test]
    fn truncates_long_note_content_for_ai_context() {
        let keys = Keys::generate();
        let content = "a".repeat(NOTE_AI_CONTENT_CHAR_LIMIT + 25);
        let expected = "a".repeat(NOTE_AI_CONTENT_CHAR_LIMIT);
        let event = EventBuilder::new(Kind::TextNote, content)
            .custom_created_at(Timestamp::from(1_700_000_000))
            .finalize(&keys)
            .unwrap();

        let formatted = format_note_context_for_ai(&event);

        assert!(formatted.contains(&format!("\n\nContent:\n{expected}")));
        assert!(formatted.contains("get_interaction_counts"));
    }
}
