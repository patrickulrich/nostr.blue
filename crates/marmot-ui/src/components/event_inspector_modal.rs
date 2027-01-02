//! Auxiliary modals for Marmot messages:
//! - "View event data" JSON Inspector (`Modal` with Copy JSON + redacted tombstones)
//! - Edit History viewer (`kind 1009`)
//! - Reaction Details sheet/modal (`kind 7`)

use dioxus::prelude::*;
use nostrblue_core::hooks::use_mute_block_cache;
use nostrblue_core::stores::{auth_store, profiles};
use nostrblue_icons::{CheckIcon, CopyIcon};
use nostrblue_platform::clipboard::copy_to_clipboard;
use nostrblue_protocol::format::truncate_pubkey;
use nostrblue_protocol::marmot_types::DecryptedMarmotMessage;
use nostrblue_shared_ui::components::{Modal, ModalSize, UserAvatar};

use super::media_attachment::MarmotMediaAttachmentView;
use super::message_index::{
    EditEntry, ReactionEntry, format_event_inspector_json, format_message_datetime,
    withholds_peer_remote_fetches,
};

#[component]
pub fn EventInspectorModal(
    message: DecryptedMarmotMessage,
    is_deleted: bool,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut copied = use_signal(|| false);
    let json = format_event_inspector_json(&message, is_deleted);
    let json_copy = json.clone();

    rsx! {
        Modal {
            open,
            on_close: Some(on_close),
            title: Some("Event Data Inspector".to_string()),
            size: Some(ModalSize::Lg),
            div { class: "p-4 space-y-3",
                div { class: "flex items-center justify-between gap-2",
                    span { class: "text-xs text-muted-foreground",
                        "Kind {message.kind} · Epoch {message.epoch}"
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                        onclick: move |_| {
                            let payload = json_copy.clone();
                            spawn(async move {
                                if copy_to_clipboard(&payload).await.is_ok() {
                                    copied.set(true);
                                    nostrblue_platform::timer::sleep_ms(1600).await;
                                    copied.set(false);
                                }
                            });
                        },
                        if *copied.read() {
                            CheckIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                            span { "Copied" }
                        } else {
                            CopyIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "Copy JSON" }
                        }
                    }
                }
                pre { class: "max-h-[60vh] overflow-auto rounded-xl bg-muted/60 border border-border p-3 text-[11px] font-mono text-foreground whitespace-pre-wrap break-all scrollbar-minimal",
                    "{json}"
                }
            }
        }
    }
}

#[component]
pub fn EditHistoryModal(
    original_content: String,
    original_ts: u64,
    edits: Vec<EditEntry>,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    rsx! {
        Modal {
            open,
            on_close: Some(on_close),
            title: Some("Edit History".to_string()),
            size: Some(ModalSize::Md),
            div { class: "p-4 space-y-3 max-h-[65vh] overflow-y-auto scrollbar-minimal",
                div { class: "rounded-xl border border-border bg-muted/40 p-3 space-y-1",
                    div { class: "flex items-center justify-between text-[11px] text-muted-foreground",
                        span { class: "font-semibold", "Original" }
                        span { "{format_message_datetime(original_ts)}" }
                    }
                    p { class: "text-sm text-foreground whitespace-pre-wrap break-words",
                        "{original_content}"
                    }
                }
                for (i, edit) in edits.iter().enumerate() {
                    div {
                        key: "edit-{edit.event_id}",
                        class: "rounded-xl border border-border bg-card p-3 space-y-1",
                        div { class: "flex items-center justify-between text-[11px] text-muted-foreground",
                            span { class: "font-semibold", "Revision {i + 1}" }
                            span { "{format_message_datetime(edit.created_at)}" }
                        }
                        p { class: "text-sm text-foreground whitespace-pre-wrap break-words",
                            "{edit.content}"
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn ReactionDetailsModal(
    group_id: String,
    reactions: Vec<ReactionEntry>,
    #[props(default = false)] withhold_remote: bool,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let (_, blocked_users_sig, _) = use_mute_block_cache();
    let is_auth = auth_store::AUTH_STATE.read().is_authenticated;
    let blocked_users = blocked_users_sig.read().clone();
    rsx! {
        Modal {
            open,
            on_close: Some(on_close),
            title: Some("Reactions".to_string()),
            size: Some(ModalSize::Sm),
            div { class: "p-4 space-y-2 max-h-[60vh] overflow-y-auto scrollbar-minimal",
                if reactions.is_empty() {
                    p { class: "text-xs text-muted-foreground text-center py-4",
                        "No reactions yet."
                    }
                } else {
                    for rxn in reactions {
                        {
                            let rxn_withhold = withholds_peer_remote_fetches(
                                withhold_remote,
                                &rxn.sender_pubkey_hex,
                                blocked_users.as_deref(),
                                is_auth,
                            );
                            let profile = profiles::get_cached_profile_tracked(&rxn.sender_pubkey_hex);
                            let name = profile
                                .as_ref()
                                .map(|p| p.get_display_name())
                                .unwrap_or_else(|| truncate_pubkey(&rxn.sender_pubkey_hex));
                            let pic = if rxn_withhold {
                                None
                            } else {
                                profile.as_ref().and_then(|p| p.picture.clone())
                            };
                            let display_emoji = if rxn.emoji == "+" {
                                "👍".to_string()
                            } else {
                                rxn.emoji.clone()
                            };
                            rsx! {
                                div {
                                    key: "rxn-detail-{rxn.event_id}",
                                    class: "flex items-center justify-between gap-3 py-1.5 px-2 rounded-xl hover:bg-accent/50",
                                    div { class: "flex items-center gap-2.5 min-w-0",
                                        UserAvatar {
                                            picture: pic,
                                            name: name.clone(),
                                            class: "w-7 h-7 rounded-full shrink-0".to_string(),
                                            author_pubkey: (!rxn_withhold).then(|| rxn.sender_pubkey_hex.clone()),
                                        }
                                        span { class: "text-sm font-medium text-foreground truncate", "{name}" }
                                    }
                                    if let Some(imeta) = rxn.custom_imeta.clone() {
                                        MarmotMediaAttachmentView {
                                            group_id: group_id.clone(),
                                            attachment: imeta,
                                            compact_emoji: true,
                                            withhold_remote: rxn_withhold,
                                        }
                                    } else {
                                        span { class: "text-base shrink-0", "{display_emoji}" }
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
