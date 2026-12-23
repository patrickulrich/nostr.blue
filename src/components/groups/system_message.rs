//! System & verified live Zap notification rows inside NIP-29 group chat.

use crate::components::icons::ZapOutlineIcon;
use crate::stores::profiles;
use crate::stores::social::group_store::{GroupMessage, SystemMessageType};
use crate::utils::{format_sats_compact, truncate_pubkey};
use dioxus::prelude::*;

#[component]
pub fn GroupSystemMessage(message: GroupMessage) -> Element {
    let target_pk = match message.system_type.as_ref() {
        Some(SystemMessageType::UserJoined { pubkey })
        | Some(SystemMessageType::UserLeft { pubkey }) => pubkey.clone(),
        Some(SystemMessageType::StatusChanged { by, .. })
        | Some(SystemMessageType::MessageDeleted { by })
        | Some(SystemMessageType::GroupDeleted { by }) => by.clone(),
        Some(SystemMessageType::ZapReceived { sender, .. }) => sender.clone(),
        None => message.author.clone(),
    };
    let recipient_pk = match message.system_type.as_ref() {
        Some(SystemMessageType::ZapReceived { recipient, .. }) => Some(recipient.clone()),
        _ => None,
    };

    let profile = crate::hooks::use_author_metadata(target_pk);
    let recipient_profile =
        crate::hooks::use_author_metadata(recipient_pk.clone().unwrap_or_default());

    let resolve_name = |pk: &str| -> String {
        profile
            .read()
            .as_ref()
            .and_then(profiles::display_name_or_name)
            .unwrap_or_else(|| truncate_pubkey(pk))
    };

    if let Some(SystemMessageType::ZapReceived {
        sender,
        recipient,
        amount_sats,
        comment,
    }) = message.system_type.as_ref()
    {
        let sender_name = resolve_name(sender);
        let recipient_name = recipient_profile
            .read()
            .as_ref()
            .and_then(profiles::display_name_or_name)
            .unwrap_or_else(|| truncate_pubkey(recipient));
        let amount_fmt = format_sats_compact(*amount_sats);
        return rsx! {
            div { class: "flex items-center justify-center py-1.5 px-3",
                div { class: "inline-flex items-center gap-1.5 flex-wrap justify-center text-xs px-3 py-1.5 rounded-full bg-amber-500/12 border border-amber-500/30 text-amber-700 dark:text-amber-300",
                    ZapOutlineIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0".to_string() }
                    span { class: "font-semibold", "{sender_name}" }
                    span { "zapped" }
                    span { class: "font-semibold", "{recipient_name}" }
                    span { class: "font-bold tabular-nums", "{amount_fmt} sats" }
                    if !comment.trim().is_empty() {
                        span { class: "text-amber-700/80 dark:text-amber-200/80 italic", "“{comment}”" }
                    }
                }
            }
        };
    }

    let text = match message.system_type.as_ref() {
        Some(SystemMessageType::UserJoined { pubkey }) => {
            format!("{} joined the group", resolve_name(pubkey))
        }
        Some(SystemMessageType::UserLeft { pubkey }) => {
            format!("{} left the group", resolve_name(pubkey))
        }
        Some(SystemMessageType::StatusChanged { by, details }) => {
            format!("{} updated group: {}", resolve_name(by), details)
        }
        Some(SystemMessageType::MessageDeleted { by }) => {
            format!("{} removed a message", resolve_name(by))
        }
        Some(SystemMessageType::GroupDeleted { by }) => {
            format!("{} deleted the group", resolve_name(by))
        }
        _ => return rsx! {},
    };

    rsx! {
        div { class: "flex items-center justify-center py-1.5 px-4",
            div { class: "text-[11px] text-muted-foreground bg-muted/60 border border-border/50 px-3 py-0.5 rounded-full",
                "{text}"
            }
        }
    }
}
