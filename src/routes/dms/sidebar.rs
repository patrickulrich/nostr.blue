//! Unified conversation row component for `/dms` backed by O(1)
//! `UNIFIED_CHAT_ROWS` + prop-memoized selection state.

use crate::components::icons::{
    AlertTriangleIcon, BellIcon, CheckIcon, ExternalLinkIcon, EyeOffIcon, FlagIcon, GlobeIcon,
    InfoIcon, LayersIcon, LockIcon, MailIcon, MoreHorizontalIcon, PinIcon, UsersIcon, VolumeIcon,
    VolumeXIcon,
};
use crate::components::{PopoverBackdrop, UserAvatar};
use crate::routes::Route;
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::social::spaces_inbox_bridge;
use crate::stores::{dms, profiles};
use crate::utils::time;
use dioxus::prelude::*;
use nostr::types::Timestamp;
use nostrblue_core::lifecycle::{
    UNIFIED_CHAT_ROWS, UnifiedChatRow, row_counts_for_badge,
};
use nostrblue_protocol::messaging_types::{
    ChatFeedType, ChatNotificationMode, UnifiedChatAvatar, UnifiedChatBucket, UnifiedChatId,
};

#[component]
pub(super) fn UnifiedChatListItem(
    chat_id: UnifiedChatId,
    is_selected: bool,
    direct_preview_override: Option<String>,
    on_select: EventHandler<UnifiedChatId>,
    on_report_direct: EventHandler<String>,
) -> Element {
    let mut show_menu = use_signal(|| false);

    let Some(row) = UNIFIED_CHAT_ROWS.resolve().get_tracked(&chat_id) else {
        return rsx! {};
    };

    let badge_count = row_counts_for_badge(&row);
    let is_muted = row.notification_mode == ChatNotificationMode::Muted;
    let is_mentions_only = row.notification_mode == ChatNotificationMode::MentionsOnly;
    let time_ago = if row.last_activity_ts > 0 {
        time::format_relative_time(Timestamp::from(row.last_activity_ts))
    } else {
        String::new()
    };

    let draft_text = if row.has_draft {
        dms::get_dm_draft_tracked(&row.room_key)
    } else {
        String::new()
    };

    let preview_text = if matches!(row.id, UnifiedChatId::Direct(_)) {
        direct_preview_override.unwrap_or_else(|| row.preview.clone())
    } else {
        row.preview.clone()
    };

    let bg_class = if is_selected {
        "bg-accent/90"
    } else {
        "hover:bg-accent/45"
    };

    let id_click = row.id.clone();
    let id_mark_read = row.id.clone();
    let room_key_pin = row.room_key.clone();
    let room_key_notif = row.room_key.clone();
    let room_key_archive = row.room_key.clone();
    let is_pinned = row.is_pinned;
    let is_archived = row.is_archived;
    let current_notif = row.notification_mode;

    // For 1:1 Direct DMs, expose profile & report actions in the row menu.
    let single_direct_peer: Option<String> = match (&row.id, &row.avatar) {
        (UnifiedChatId::Direct(key), UnifiedChatAvatar::SingleUser(pk)) if !key.contains(',') => {
            Some(pk.clone())
        }
        _ => None,
    };
    let direct_key_for_report = match &row.id {
        UnifiedChatId::Direct(key) => Some(key.clone()),
        _ => None,
    };

    let standalone_route: Option<Route> = match &row.id {
        UnifiedChatId::Marmot(gid) if !gid.starts_with("welcome:") => {
            Some(Route::MarmotGroup {
                group_id: gid.clone(),
            })
        }
        UnifiedChatId::Marmot(_) => Some(Route::MarmotHome {}),
        UnifiedChatId::Nip29 { relay, group_id } => {
            use base64::Engine as _;
            let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(relay.as_bytes());
            Some(Route::GroupDetail {
                encoded_relay: encoded,
                group_id: group_id.clone(),
                invite: None,
            })
        }
        UnifiedChatId::Nip29Relay { .. } => Some(Route::Groups {}),
        UnifiedChatId::Nip28(ch) => Some(Route::ChatDetail {
            channel_id: ch.clone(),
        }),
        UnifiedChatId::Direct(_) => None,
    };

    let badge_bg_cls = if is_muted {
        "min-w-[20px] h-5 px-1.5 rounded-full bg-muted text-muted-foreground text-[10px] font-bold flex items-center justify-center"
    } else if row.protocol == ChatFeedType::Marmot {
        "min-w-[20px] h-5 px-1.5 rounded-full bg-emerald-500 text-white text-[10px] font-bold flex items-center justify-center"
    } else if row.protocol == ChatFeedType::Nip29 {
        "min-w-[20px] h-5 px-1.5 rounded-full bg-sky-500 text-white text-[10px] font-bold flex items-center justify-center"
    } else if row.protocol == ChatFeedType::Nip28 {
        "min-w-[20px] h-5 px-1.5 rounded-full bg-indigo-500 text-white text-[10px] font-bold flex items-center justify-center"
    } else {
        "min-w-[20px] h-5 px-1.5 rounded-full bg-blue-500 text-white text-[10px] font-bold flex items-center justify-center"
    };

    rsx! {
        div {
            class: "relative px-3.5 py-3 cursor-pointer transition group {bg_class}",
            onclick: move |_| on_select.call(id_click.clone()),
            div { class: "flex items-center gap-3 min-w-0",
                // Avatar with subtle protocol badge
                div { class: "relative shrink-0",
                    {render_row_avatar(&row)}
                    span {
                        title: "{row.protocol.label()}",
                        class: match row.protocol {
                            ChatFeedType::Marmot => "absolute -bottom-0.5 -right-0.5 w-4 h-4 rounded-full bg-emerald-500 text-white flex items-center justify-center ring-2 ring-background",
                            ChatFeedType::Nip04 => "absolute -bottom-0.5 -right-0.5 w-4 h-4 rounded-full bg-amber-500 text-white flex items-center justify-center ring-2 ring-background",
                            ChatFeedType::Nip29 => "absolute -bottom-0.5 -right-0.5 w-4 h-4 rounded-full bg-sky-500 text-white flex items-center justify-center ring-2 ring-background",
                            ChatFeedType::Nip28 => "absolute -bottom-0.5 -right-0.5 w-4 h-4 rounded-full bg-indigo-500 text-white flex items-center justify-center ring-2 ring-background",
                            ChatFeedType::Nip17 => "absolute -bottom-0.5 -right-0.5 w-4 h-4 rounded-full bg-blue-500 text-white flex items-center justify-center ring-2 ring-background",
                        },
                        match row.protocol {
                            ChatFeedType::Marmot => rsx! { LockIcon { class: "w-2.5 h-2.5".to_string() } },
                            ChatFeedType::Nip04 => rsx! { AlertTriangleIcon { class: "w-2.5 h-2.5".to_string() } },
                            ChatFeedType::Nip29 => rsx! { UsersIcon { class: "w-2.5 h-2.5".to_string() } },
                            ChatFeedType::Nip28 => rsx! { GlobeIcon { class: "w-2.5 h-2.5".to_string() } },
                            ChatFeedType::Nip17 => rsx! { MailIcon { class: "w-2.5 h-2.5".to_string() } },
                        }
                    }
                }

                // Title, protocol cues & preview
                div { class: "flex-1 min-w-0",
                    div { class: "flex items-center justify-between gap-2 mb-0.5",
                        div { class: "flex items-center gap-1 min-w-0",
                            if is_pinned {
                                PinIcon { class: "w-3 h-3 text-blue-500 shrink-0".to_string(), filled: true }
                            }
                            p { class: "font-semibold text-sm text-foreground truncate", "{row.title}" }
                            if row.protocol == ChatFeedType::Marmot && row.is_post_quantum {
                                span { class: "px-1 py-0.25 rounded bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[9px] font-bold shrink-0",
                                    "PQ"
                                }
                            } else if row.protocol == ChatFeedType::Nip04 {
                                span { class: "px-1 py-0.25 rounded bg-amber-500/15 text-amber-700 dark:text-amber-300 text-[9px] font-semibold shrink-0",
                                    "Legacy"
                                }
                            }
                            if row.is_pending_invite {
                                span { class: "px-1.5 py-0.25 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 text-[9px] font-bold shrink-0",
                                    "Invite"
                                }
                            }
                            if is_muted {
                                VolumeXIcon { class: "w-3 h-3 text-muted-foreground shrink-0".to_string() }
                            } else if is_mentions_only {
                                BellIcon { class: "w-3 h-3 text-muted-foreground shrink-0".to_string() }
                            }
                        }
                        if !time_ago.is_empty() {
                            span { class: "text-[11px] text-muted-foreground shrink-0", "{time_ago}" }
                        }
                    }
                    if !draft_text.trim().is_empty() {
                        p { class: "text-xs truncate",
                            span { class: "font-semibold text-amber-600 dark:text-amber-400", "Draft: " }
                            span { class: "text-muted-foreground", "{draft_text}" }
                        }
                    } else {
                        p { class: "text-xs text-muted-foreground truncate", "{preview_text}" }
                    }
                }

                // Unread pill + action trigger
                div { class: "flex items-center gap-1 shrink-0",
                    if badge_count > 0 {
                        span { class: "{badge_bg_cls}",
                            if badge_count > 99 { "99+" } else { "{badge_count}" }
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Conversation actions",
                        class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-background/80 opacity-80 sm:opacity-0 sm:group-hover:opacity-100 focus:opacity-100 transition cursor-pointer",
                        onclick: move |e| {
                            e.stop_propagation();
                            let next = !*show_menu.peek();
                            show_menu.set(next);
                        },
                        MoreHorizontalIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }

            if *show_menu.read() {
                PopoverBackdrop {
                    on_close: move |_| show_menu.set(false),
                    z_class: "z-30".to_string(),
                }
                div {
                    class: "absolute right-3 top-11 z-40 w-48 rounded-2xl border border-border bg-card/95 backdrop-blur-xl shadow-xl py-1 text-xs",
                    onclick: move |e| e.stop_propagation(),
                    button {
                        r#type: "button",
                        class: "w-full px-3 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground cursor-pointer",
                        onclick: move |_| {
                            dms::toggle_pin_room(&room_key_pin);
                            show_menu.set(false);
                        },
                        PinIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string(), filled: is_pinned }
                        if is_pinned { "Unpin" } else { "Pin to top" }
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-3 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground cursor-pointer",
                        onclick: move |_| {
                            match &id_mark_read {
                                UnifiedChatId::Direct(pk) => dms::mark_conversation_read(pk),
                                UnifiedChatId::Marmot(gid) if !gid.starts_with("welcome:") => {
                                    dms::mark_mls_group_read(gid);
                                }
                                UnifiedChatId::Nip29 { relay, group_id } => {
                                    spaces_inbox_bridge::mark_nip29_group_read(relay, group_id);
                                }
                                UnifiedChatId::Nip28(ch) => {
                                    spaces_inbox_bridge::mark_nip28_channel_read(ch);
                                }
                                _ => {}
                            }
                            show_menu.set(false);
                        },
                        CheckIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                        "Mark read"
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-3 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground cursor-pointer",
                        onclick: move |_| {
                            let next = match current_notif {
                                ChatNotificationMode::All => ChatNotificationMode::MentionsOnly,
                                ChatNotificationMode::MentionsOnly => ChatNotificationMode::Muted,
                                ChatNotificationMode::Muted => ChatNotificationMode::All,
                            };
                            dms::set_room_notification_mode(&room_key_notif, next);
                            show_menu.set(false);
                        },
                        if is_muted {
                            VolumeIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                            "Alerts: Muted → All"
                        } else if is_mentions_only {
                            VolumeXIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                            "Alerts: Mentions → Mute"
                        } else {
                            BellIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                            "Alerts: All → Mentions"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-3 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground cursor-pointer",
                        onclick: move |_| {
                            dms::toggle_archive_room(&room_key_archive);
                            show_menu.set(false);
                        },
                        EyeOffIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                        if is_archived { "Unarchive" } else { "Archive" }
                    }
                    if let Some(route) = standalone_route {
                        Link {
                            to: route,
                            class: "w-full px-3 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground",
                            onclick: move |_| show_menu.set(false),
                            ExternalLinkIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                            "Open full view"
                        }
                    }
                    if let Some(ref peer_pk) = single_direct_peer {
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(peer_pk),
                            },
                            class: "w-full px-3 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground",
                            onclick: move |_| show_menu.set(false),
                            InfoIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                            "View profile"
                        }
                        if let Some(ref dkey) = direct_key_for_report {
                            {
                                let dkey_rep = dkey.clone();
                                rsx! {
                                    button {
                                        r#type: "button",
                                        class: "w-full px-3 py-2 text-left hover:bg-destructive/10 text-destructive flex items-center gap-2 cursor-pointer",
                                        onclick: move |_| {
                                            show_menu.set(false);
                                            on_report_direct.call(dkey_rep.clone());
                                        },
                                        FlagIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Block & Report"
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

fn render_row_avatar(row: &UnifiedChatRow) -> Element {
    // Zero-fetch privacy wall (`W2-P1-13`): pending invitations AND unaccepted
    // NIP-17 Message Requests NEVER trigger remote avatar or image fetches from
    // the sidebar before explicit acceptance.
    if row.is_pending_invite {
        return rsx! {
            div { class: "w-11 h-11 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 flex items-center justify-center shrink-0 font-bold text-sm",
                LockIcon { class: "w-5 h-5".to_string() }
            }
        };
    }
    if row.bucket == UnifiedChatBucket::Requests {
        return rsx! {
            UserAvatar {
                picture: None,
                name: row.title.clone(),
                class: "w-11 h-11 rounded-full shrink-0".to_string(),
                author_pubkey: None,
            }
        };
    }
    match &row.avatar {
        UnifiedChatAvatar::SingleUser(pk) if !pk.is_empty() => {
            let prof = profiles::get_cached_profile_tracked(pk);
            let pic = prof.as_ref().and_then(|p| p.picture.clone());
            rsx! {
                UserAvatar {
                    picture: pic,
                    name: row.title.clone(),
                    class: "w-11 h-11 rounded-full shrink-0".to_string(),
                    author_pubkey: Some(pk.clone()),
                }
            }
        }
        UnifiedChatAvatar::ImageUrl(url)
            if !url.contains('#')
                && crate::utils::validation::is_public_media_url(url.trim()) =>
        {
            let safe_url = url.trim();
            rsx! {
                img {
                    src: "{safe_url}",
                    alt: "{row.title}",
                    class: "w-11 h-11 rounded-full object-cover bg-muted shrink-0",
                }
            }
        }
        UnifiedChatAvatar::MultiUser(pks) if !pks.is_empty() => {
            let pks_slice: Vec<String> = pks.iter().take(2).cloned().collect();
            rsx! {
                div { class: "relative w-11 h-11 shrink-0",
                    for (idx, pk) in pks_slice.into_iter().enumerate() {
                        {
                            let prof = profiles::get_cached_profile_tracked(&pk);
                            let pic = prof.as_ref().and_then(|p| p.picture.clone());
                            let nm = prof
                                .as_ref()
                                .map(|p| p.get_display_name())
                                .unwrap_or_else(|| crate::utils::truncate_pubkey(&pk));
                            let pos = if idx == 0 {
                                "absolute top-0 left-0 w-7 h-7 rounded-full ring-2 ring-background"
                            } else {
                                "absolute bottom-0 right-0 w-7 h-7 rounded-full ring-2 ring-background"
                            };
                            rsx! {
                                UserAvatar {
                                    key: "multi-{idx}-{pk}",
                                    picture: pic,
                                    name: nm,
                                    class: pos.to_string(),
                                    author_pubkey: Some(pk),
                                }
                            }
                        }
                    }
                }
            }
        }
        UnifiedChatAvatar::EncryptedMarmotAvatar {
            mls_group_id_hex,
            blob_hash_hex,
        } if !blob_hash_hex.is_empty() => rsx! {
            MarmotEncryptedSidebarAvatar {
                key: "enc-av-{mls_group_id_hex}-{blob_hash_hex}",
                group_id: mls_group_id_hex.clone(),
                blob_hash: blob_hash_hex.clone(),
                title: row.title.clone(),
            }
        },
        UnifiedChatAvatar::EncryptedMarmotAvatar { .. } => rsx! {
            div { class: "w-11 h-11 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 flex items-center justify-center shrink-0 font-bold text-sm",
                LockIcon { class: "w-5 h-5".to_string() }
            }
        },
        UnifiedChatAvatar::RelayIcon(_) => rsx! {
            div { class: "w-11 h-11 rounded-full bg-sky-500/12 text-sky-500 flex items-center justify-center shrink-0",
                LayersIcon { class: "w-5 h-5".to_string() }
            }
        },
        _ => {
            if row.protocol == ChatFeedType::Marmot {
                rsx! {
                    div { class: "w-11 h-11 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 flex items-center justify-center shrink-0",
                        LockIcon { class: "w-5 h-5".to_string() }
                    }
                }
            } else if row.protocol == ChatFeedType::Nip29 {
                rsx! {
                    div { class: "w-11 h-11 rounded-full bg-sky-500/12 text-sky-500 flex items-center justify-center shrink-0",
                        LayersIcon { class: "w-5 h-5".to_string() }
                    }
                }
            } else if row.protocol == ChatFeedType::Nip28 {
                rsx! {
                    div { class: "w-11 h-11 rounded-full bg-indigo-500/12 text-indigo-500 flex items-center justify-center shrink-0",
                        GlobeIcon { class: "w-5 h-5".to_string() }
                    }
                }
            } else {
                rsx! {
                    div { class: "w-11 h-11 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center shrink-0",
                        UsersIcon { class: "w-5 h-5".to_string() }
                    }
                }
            }
        }
    }
}

/// Decrypted `0x8002` encrypted Marmot group avatar for accepted `/dms` sidebar rows.
/// Enforces trusted-Blossom origin gating and cleans up platform object URLs on drop.
#[component]
fn MarmotEncryptedSidebarAvatar(
    group_id: String,
    blob_hash: String,
    title: String,
) -> Element {
    let mut avatar_src: Signal<Option<(String, bool)>> = use_signal(|| None);
    let stale = crate::hooks::use_stale_guard();

    use_drop(move || {
        if let Some((url, true)) = avatar_src.peek().clone() {
            crate::platform::download::revoke_object_url(Some(&url));
        }
    });

    use_effect(use_reactive((&group_id, &blob_hash), move |(gid, hash)| {
        let stamp = stale.bump();
        if let Some((old_url, true)) = avatar_src.peek().clone() {
            crate::platform::download::revoke_object_url(Some(&old_url));
        }
        avatar_src.set(None);
        if hash.is_empty() {
            return;
        }
        // Only auto-fetch `0x8002` sidebar avatars when configured Blossom servers
        // cover the group's endpoints (or default Blossom fallback).
        let group_opt = nostrblue_core::lifecycle::MARMOT_GROUPS
            .peek()
            .iter()
            .find(|g| g.mls_group_id_hex.eq_ignore_ascii_case(&gid))
            .cloned();
        let Some(group) = group_opt else {
            return;
        };
        if group.pending_confirmation
            || group.is_removed
            || group.lifecycle == nostrblue_protocol::marmot_types::GroupLifecycle::Disbanded
        {
            return;
        }
        let trusted = crate::stores::blossom_store::get_servers();
        let endpoints_trusted =
            group_blossom_endpoints_trusted(&group.blossom_endpoints, &trusted);
        if !endpoints_trusted {
            return;
        }
        spawn(async move {
            let Some(port) = nostrblue_core::lifecycle::marmot_ui_port() else {
                return;
            };
            if let Ok(Some(av)) = port.fetch_and_decrypt_group_avatar(gid).await {
                if stale.is_stale(stamp) {
                    return;
                }
                if let Some(url) =
                    crate::platform::download::create_object_url(&av.bytes, &av.mime_type)
                {
                    avatar_src.set(Some((url, true)));
                } else {
                    use base64::Engine as _;
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&av.bytes);
                    avatar_src.set(Some((format!("data:{};base64,{b64}", av.mime_type), false)));
                }
            }
        });
    }));

    if let Some((ref src, _)) = *avatar_src.read() {
        rsx! {
            img {
                src: "{src}",
                alt: "{title}",
                class: "w-11 h-11 rounded-full object-cover bg-muted shrink-0",
            }
        }
    } else {
        rsx! {
            div { class: "w-11 h-11 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 flex items-center justify-center shrink-0 font-bold text-sm",
                LockIcon { class: "w-5 h-5".to_string() }
            }
        }
    }
}

fn canonical_https_origin(raw: &str) -> Option<(String, u16)> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('#')
        || !crate::utils::validation::is_public_media_url(trimmed)
    {
        return None;
    }
    let parsed = crate::utils::validation::parse_http_url(trimmed)?;
    if parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let port = parsed.port_or_known_default()?;
    Some((host, port))
}

/// True when `group.blossom_endpoints` is either empty (so avatar fetch falls
/// back exclusively to the user's own configured trusted Blossom servers) or
/// every advertised group Blossom endpoint matches a configured trusted HTTPS
/// Blossom origin (`P3-06`).
fn group_blossom_endpoints_trusted(
    blossom_endpoints: &[String],
    trusted_servers: &[String],
) -> bool {
    if blossom_endpoints.is_empty() {
        return true;
    }
    let trusted_origins: Vec<(String, u16)> = trusted_servers
        .iter()
        .filter_map(|srv| canonical_https_origin(srv))
        .collect();
    if trusted_origins.is_empty() {
        return false;
    }
    blossom_endpoints.iter().all(|ep| {
        canonical_https_origin(ep).is_some_and(|origin| trusted_origins.contains(&origin))
    })
}

#[cfg(test)]
mod avatar_trust_tests {
    use super::*;

    #[test]
    fn group_blossom_endpoints_trusted_allows_empty_and_checks_canonical_https_origins() {
        let trusted = vec!["https://blossom.example.com".to_string()];
        // Empty endpoints fall back to the user's own trusted Blossom servers -> allowed (`P3-06`).
        assert!(group_blossom_endpoints_trusted(&[], &trusted));
        // Equivalent origin with explicit default port / trailing slash -> allowed.
        assert!(group_blossom_endpoints_trusted(
            &["https://BLOSSOM.example.com:443/".to_string()],
            &trusted
        ));
        // Untrusted third-party origin -> rejected.
        assert!(!group_blossom_endpoints_trusted(
            &["https://tracker.evil.example/".to_string()],
            &trusted
        ));
        // Non-HTTPS or loopback/SSRF endpoints -> rejected even if listed.
        assert!(!group_blossom_endpoints_trusted(
            &["http://blossom.example.com".to_string()],
            &trusted
        ));
        assert!(!group_blossom_endpoints_trusted(
            &["https://127.0.0.1/".to_string()],
            &["https://127.0.0.1/".to_string()]
        ));
    }
}
