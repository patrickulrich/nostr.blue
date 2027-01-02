//! Unified multi-protocol messaging inbox projector.
//!
//! Merges direct conversations (NIP-17 & NIP-04), Marmot MLS groups and pending
//! welcomes, and (in Milestone 4, opt-in) NIP-29 relay groups & NIP-28 public
//! channels into the two-tier reactive store in `nostrblue_core::lifecycle`:
//! - `UNIFIED_CHAT_INDEX: GlobalSignal<Vec<UnifiedChatIndexEntry>>`
//! - `UNIFIED_CHAT_ROWS: GlobalEntityStore<UnifiedChatId, UnifiedChatRow>`
//!
//! Uses a single unread predicate (`row_counts_for_badge`) across conversation
//! rows, `SidebarItem::Messages`, and `SidebarItem::Marmot`.

use std::collections::{HashMap, HashSet};

use dioxus::prelude::*;
use nostrblue_core::lifecycle::{
    MARMOT_GROUPS, MARMOT_MESSAGES, MARMOT_MESSAGES_REVISION, MARMOT_PENDING_WELCOMES,
    UNIFIED_CHAT_INDEX, UNIFIED_CHAT_ROWS, UnifiedChatIndexEntry, UnifiedChatRow,
    row_counts_for_badge,
};
use nostrblue_core::route_paths;
use nostrblue_protocol::CompactSortExt;
use nostrblue_protocol::marmot_types::{
    DecryptedMarmotMessage, GroupLifecycle, KIND_INNER_ADMIN_REMOVE, KIND_INNER_CHAT_RUMOR,
    KIND_INNER_DELETE, KIND_INNER_EDIT, KIND_INNER_POLL, KIND_INNER_SYSTEM,
    KIND_INNER_THREAD_REPLY,
};
use nostrblue_protocol::messaging_types::{
    ChatFeedType, UnifiedChatAvatar, UnifiedChatBucket, UnifiedChatId, sanitize_chat_preview,
};

use crate::stores::entity_store::EntityStoreExt;
use crate::stores::social::{dms, wot_store};
use crate::stores::{auth_store, profiles};
use crate::utils::format::format_npub_short;

/// Clamp a sender-asserted inbox activity timestamp to `now_secs + MAX_CURSOR_FUTURE_SKEW_SECS`
/// so future-dated DMs, Marmot messages, pending welcomes, or Spaces posts cannot
/// pin a conversation to the top of the unified inbox forever (`P2-42`).
pub(crate) fn clamp_inbox_activity_ts(raw_ts: u64, now_secs: u64) -> u64 {
    raw_ts.min(now_secs.saturating_add(dms::MAX_CURSOR_FUTURE_SKEW_SECS))
}

fn is_visible_marmot_preview_kind(kind: u16) -> bool {
    matches!(
        kind,
        KIND_INNER_CHAT_RUMOR
            | KIND_INNER_THREAD_REPLY
            | KIND_INNER_POLL
            | KIND_INNER_SYSTEM
            | nostrblue_protocol::nip52::KIND_DATE_CALENDAR_EVENT
            | nostrblue_protocol::nip52::KIND_TIME_CALENDAR_EVENT
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MarmotDeletionKind {
    Author,
    Admin,
}

fn marmot_event_id_is_valid(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn parse_marmot_admin_remove_target(tags: &[Vec<String>], content: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Decision {
        v: u8,
        action: String,
    }
    let decision: Decision = serde_json::from_str(content).ok()?;
    if decision.v != 1 || decision.action != "remove" {
        return None;
    }
    let mut targets: Vec<String> = tags
        .iter()
        .filter(|t| t.first().map(String::as_str) == Some("e"))
        .map(|t| t.get(1).filter(|id| marmot_event_id_is_valid(id)).cloned())
        .collect::<Option<Vec<_>>>()?;
    (targets.len() == 1).then(|| targets.remove(0))
}

type MarmotDeletionsAndEdits<'a> = (
    HashMap<String, MarmotDeletionKind>,
    HashMap<String, (u64, &'a str, &'a str)>,
);

/// Resolve verified author/admin deletions and latest author edits over a
/// group's decrypted messages so unified inbox previews never leak tombstoned
/// or superseded plaintext and deleted messages never inflate unread badges.
fn resolve_marmot_deletions_and_edits<'a>(
    valid_msgs: &[&'a DecryptedMarmotMessage],
) -> MarmotDeletionsAndEdits<'a> {
    let mut by_id: HashMap<String, &'a DecryptedMarmotMessage> =
        HashMap::with_capacity(valid_msgs.len());
    for m in valid_msgs {
        by_id.insert(m.event_id.to_ascii_lowercase(), m);
    }

    let mut deletions: HashMap<String, MarmotDeletionKind> = HashMap::new();
    let mut latest_edits: HashMap<String, (u64, &'a str, &'a str)> = HashMap::new();

    for m in valid_msgs {
        match m.kind {
            KIND_INNER_DELETE => {
                for tag in &m.tags {
                    if tag.first().map(String::as_str) == Some("e")
                        && let Some(raw_target) = tag.get(1)
                        && !raw_target.is_empty()
                    {
                        let target_key = raw_target.to_ascii_lowercase();
                        let author_matches = by_id.get(&target_key).is_some_and(|orig| {
                            orig.sender_pubkey_hex
                                .eq_ignore_ascii_case(&m.sender_pubkey_hex)
                        });
                        if author_matches {
                            deletions
                                .entry(target_key)
                                .or_insert(MarmotDeletionKind::Author);
                        }
                    }
                }
            }
            KIND_INNER_ADMIN_REMOVE => {
                if m.moderation_grant == Some(true)
                    && let Some(target_id) = parse_marmot_admin_remove_target(&m.tags, &m.content)
                {
                    deletions.insert(target_id, MarmotDeletionKind::Admin);
                }
            }
            KIND_INNER_EDIT => {
                if let Some(raw_target) = m
                    .tags
                    .iter()
                    .find(|t| t.first().map(String::as_str) == Some("e"))
                    .and_then(|t| t.get(1))
                    .filter(|s| !s.is_empty())
                {
                    let target_key = raw_target.to_ascii_lowercase();
                    let author_matches = by_id.get(&target_key).is_none_or(|orig| {
                        orig.sender_pubkey_hex
                            .eq_ignore_ascii_case(&m.sender_pubkey_hex)
                    });
                    if author_matches {
                        let cand = (m.created_at, m.event_id.as_str(), m.content.as_str());
                        let replace = match latest_edits.get(&target_key) {
                            None => true,
                            Some(&(prev_ts, prev_id, _)) => {
                                (cand.0, cand.1) >= (prev_ts, prev_id)
                            }
                        };
                        if replace {
                            latest_edits.insert(target_key, cand);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    (deletions, latest_edits)
}

fn marmot_message_mentions_pubkey(msg: &DecryptedMarmotMessage, pubkey_hex: &str) -> bool {
    if pubkey_hex.is_empty() {
        return false;
    }
    msg.tags.iter().any(|t| {
        t.first().map(String::as_str) == Some("p")
            && t.get(1)
                .is_some_and(|v| v.eq_ignore_ascii_case(pubkey_hex))
    })
}

fn is_known_direct_convo(
    convo: &dms::Conversation,
    our_hex: &str,
    prefs: &dms::DmPrefsData,
) -> bool {
    if prefs
        .accepted_requests
        .iter()
        .any(|k| k.eq_ignore_ascii_case(&convo.pubkey))
        || prefs
            .pinned_rooms
            .iter()
            .any(|k| k.eq_ignore_ascii_case(&convo.pubkey))
    {
        return true;
    }
    if !convo.messages.is_empty() {
        return convo.messages.iter().any(|m| {
            let sender_hex = m.sender().to_hex();
            (!our_hex.is_empty() && sender_hex.eq_ignore_ascii_case(our_hex))
                || wot_store::is_known_or_trusted(&sender_hex)
        });
    }
    let peers = if convo.participants.is_empty() {
        vec![convo.pubkey.clone()]
    } else {
        convo.participants.clone()
    };
    peers.iter().any(|pk| {
        (!our_hex.is_empty() && pk.eq_ignore_ascii_case(our_hex))
            || wot_store::is_known_or_trusted(pk)
    })
}

fn resolve_profile_name_peek(pk_hex: &str) -> String {
    profiles::get_cached_profile(pk_hex)
        .map(|p| p.get_display_name())
        .unwrap_or_else(|| format_npub_short(pk_hex))
}

fn build_direct_rows(
    our_hex: &str,
    prefs: &dms::DmPrefsData,
    drafts: &HashMap<String, String>,
    deliveries: &HashMap<nostr::event::EventId, dms::DmDeliveryRecord>,
) -> Vec<UnifiedChatRow> {
    let convos = dms::CONVERSATIONS.resolve().snapshot_entries();
    let decrypted_store = dms::DECRYPTED_BY_PARTNER.resolve();
    let read_store = dms::DM_LAST_READ.resolve();
    let own_handles = dms::own_mention_handles_for(our_hex);
    let now = crate::platform::timestamp::now_secs();
    let mut rows = Vec::with_capacity(convos.len());

    for (_, convo) in convos {
        let active_msgs: Vec<&dms::ConversationMessage> = convo
            .messages
            .iter()
            .filter(|m| !nostrblue_protocol::event::tags_expired_at(m.tags(), now))
            .collect();
        let room_key = convo.pubkey.to_ascii_lowercase();
        let is_archived = prefs
            .archived_rooms
            .iter()
            .any(|k| k.eq_ignore_ascii_case(&room_key));
        let is_pinned = prefs
            .pinned_rooms
            .iter()
            .any(|k| k.eq_ignore_ascii_case(&room_key));
        let has_draft = drafts
            .get(&convo.pubkey)
            .or_else(|| drafts.get(&room_key))
            .is_some_and(|d| !d.trim().is_empty());
        let has_pending_sends = deliveries.values().any(|rec| {
            rec.conversation_key.eq_ignore_ascii_case(&convo.pubkey)
                && matches!(rec.status, dms::DmDeliveryStatus::Sending)
        });
        // W2-P1-14 / W2-P1-16: Skip empty conversations (zero non-expired
        // messages, e.g. tombstone-only or expired-only threads) unless pinned,
        // holding a draft, or actively sending.
        if active_msgs.is_empty() && !is_pinned && !has_draft && !has_pending_sends {
            continue;
        }
        let protocol = match active_msgs.last() {
            Some(dms::ConversationMessage::Nip04 { .. }) => ChatFeedType::Nip04,
            _ => ChatFeedType::Nip17,
        };
        let notification_mode = dms::room_notification_mode_peek(&room_key);
        let bucket = if is_archived {
            UnifiedChatBucket::Archived
        } else if is_known_direct_convo(&convo, our_hex, prefs) {
            UnifiedChatBucket::Known
        } else {
            UnifiedChatBucket::Requests
        };

        let title = if convo.is_group() {
            if let Some(ref subj) = convo.subject
                && !subj.trim().is_empty()
            {
                subj.clone()
            } else {
                let names: Vec<String> = convo
                    .participants
                    .iter()
                    .take(3)
                    .map(|pk| resolve_profile_name_peek(pk))
                    .collect();
                if names.is_empty() {
                    format!("Group ({} people)", convo.participants.len() + 1)
                } else if convo.participants.len() > names.len() {
                    format!(
                        "{} +{}",
                        names.join(", "),
                        convo.participants.len() - names.len()
                    )
                } else {
                    names.join(", ")
                }
            }
        } else {
            let peer = convo
                .participants
                .first()
                .cloned()
                .unwrap_or_else(|| convo.pubkey.clone());
            resolve_profile_name_peek(&peer)
        };

        let avatar = if convo.is_group() {
            UnifiedChatAvatar::MultiUser(convo.participants.iter().take(3).cloned().collect())
        } else {
            let peer = convo
                .participants
                .first()
                .cloned()
                .unwrap_or_else(|| convo.pubkey.clone());
            UnifiedChatAvatar::SingleUser(peer)
        };

        let last_msg = active_msgs.last().copied();
        let last_activity_ts = last_msg
            .map(|m| clamp_inbox_activity_ts(m.created_at().as_secs(), now))
            .unwrap_or(0);
        let preview_sender_pubkey = last_msg.map(|m| m.sender().to_hex());
        let decrypted_preview = decrypted_store.peek_entry(&convo.pubkey).and_then(|list| {
            list.into_iter()
                .rev()
                .find(|(m, _)| !nostrblue_protocol::event::tags_expired_at(m.tags(), now))
                .map(|(_, body)| body)
        });
        let preview = if let Some(body) = decrypted_preview {
            match body {
                dms::DecryptedMessageBody::Plaintext(plain) => sanitize_chat_preview(&plain, 80),
                dms::DecryptedMessageBody::DecryptFailed { .. } => {
                    "Unable to decrypt — open to retry".to_string()
                }
            }
        } else if let Some(msg) = last_msg {
            if msg.encrypted_file_attachment().is_some() {
                "Encrypted attachment".to_string()
            } else {
                match msg {
                    dms::ConversationMessage::Nip17 { rumor, .. }
                        if !rumor.content.trim().is_empty() =>
                    {
                        sanitize_chat_preview(&rumor.content, 80)
                    }
                    _ => "Encrypted message".to_string(),
                }
            }
        } else {
            "No messages yet".to_string()
        };

        let last_read = read_store.peek_entry(&convo.pubkey).unwrap_or(0);
        let active_is_open =
            dms::ACTIVE_DM_CONVERSATION.peek().as_deref() == Some(convo.pubkey.as_str());
        let unread_count = if active_is_open {
            0
        } else if active_msgs.len() != convo.messages.len() {
            active_msgs
                .iter()
                .filter(|m| {
                    !m.sender().to_hex().eq_ignore_ascii_case(our_hex)
                        && dms::is_countable_unread_ts_pub(m.created_at().as_secs(), last_read, now)
                })
                .count() as u32
        } else {
            convo.unread_count as u32
        };
        let unread_mention_count = if convo.is_group() {
            if unread_count == 0 {
                0
            } else {
                active_msgs
                    .iter()
                    .filter(|m| {
                        !m.sender().to_hex().eq_ignore_ascii_case(our_hex)
                            && dms::is_countable_unread_ts_pub(
                                m.created_at().as_secs(),
                                last_read,
                                now,
                            )
                            && dms::rumor_explicitly_mentions_us(
                                m,
                                &convo.messages,
                                our_hex,
                                &own_handles,
                            )
                    })
                    .count() as u32
            }
        } else {
            unread_count
        };

        rows.push(UnifiedChatRow {
            id: UnifiedChatId::Direct(convo.pubkey.clone()),
            room_key,
            protocol,
            bucket,
            title,
            preview,
            preview_sender_pubkey,
            avatar,
            last_activity_ts,
            unread_count,
            unread_mention_count,
            notification_mode,
            is_pinned,
            is_archived,
            is_pending_invite: false,
            is_post_quantum: false,
            has_draft,
            has_pending_sends,
            target_route: route_paths::dms(),
        });
    }

    rows
}

fn build_marmot_rows(
    our_hex: &str,
    prefs: &dms::DmPrefsData,
    read_map: &HashMap<String, u64>,
    drafts: &HashMap<String, String>,
) -> Vec<UnifiedChatRow> {
    let groups = MARMOT_GROUPS.peek().clone();
    let welcomes = MARMOT_PENDING_WELCOMES.peek().clone();
    let msg_store = MARMOT_MESSAGES.resolve();
    let now = crate::platform::timestamp::now_secs();
    let mut rows = Vec::with_capacity(groups.len() + welcomes.len());

    for g in &groups {
        // Internal linked-device sync groups (0x800e/0x800f) live in `/marmot/devices`,
        // never cluttering the user's conversation list.
        if g.is_device_group {
            continue;
        }
        let gid_lower = g.mls_group_id_hex.to_ascii_lowercase();
        let room_key = dms::mls_read_key(&gid_lower);
        let is_archived = prefs
            .archived_rooms
            .iter()
            .any(|k| k.eq_ignore_ascii_case(&room_key));
        let is_pinned = prefs
            .pinned_rooms
            .iter()
            .any(|k| k.eq_ignore_ascii_case(&room_key));
        let notification_mode = dms::room_notification_mode_peek(&room_key);
        let bucket = if is_archived {
            UnifiedChatBucket::Archived
        } else if g.pending_confirmation {
            UnifiedChatBucket::Requests
        } else {
            UnifiedChatBucket::Known
        };

        let other_members: Vec<String> = g
            .members
            .iter()
            .filter(|pk| our_hex.is_empty() || !pk.eq_ignore_ascii_case(our_hex))
            .cloned()
            .collect();
        let is_one_to_one = g.name.trim().is_empty() && other_members.len() == 1;

        let title = if !g.name.trim().is_empty() {
            g.name.clone()
        } else if is_one_to_one {
            resolve_profile_name_peek(&other_members[0])
        } else if !other_members.is_empty() {
            let names: Vec<String> = other_members
                .iter()
                .take(3)
                .map(|pk| resolve_profile_name_peek(pk))
                .collect();
            names.join(", ")
        } else {
            "Encrypted Group".to_string()
        };

        let trusted_blossom = crate::stores::blossom_store::get_servers();
        let is_trusted_avatar_url = |raw: &str| -> bool {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.contains('#')
                || !crate::utils::validation::is_public_media_url(trimmed)
            {
                return false;
            }
            let Some(parsed) = crate::utils::validation::parse_http_url(trimmed) else {
                return false;
            };
            if parsed.scheme() != "https" {
                return false;
            }
            let Some(host) = parsed.host_str().map(|h| h.to_ascii_lowercase()) else {
                return false;
            };
            let Some(port) = parsed.port_or_known_default() else {
                return false;
            };
            trusted_blossom.iter().any(|srv| {
                crate::utils::validation::parse_http_url(srv.trim()).is_some_and(|p| {
                    p.scheme() == "https"
                        && p.host_str()
                            .is_some_and(|h| h.eq_ignore_ascii_case(&host))
                        && p.port_or_known_default() == Some(port)
                })
            })
        };

        let avatar = if g.pending_confirmation {
            // Strict zero-fetch privacy wall: pending invitations NEVER expose
            // remote `ImageUrl` or inviter `SingleUser` avatars to the sidebar.
            UnifiedChatAvatar::EncryptedMarmotAvatar {
                mls_group_id_hex: gid_lower.clone(),
                blob_hash_hex: String::new(),
            }
        } else if let Some(ref enc_hash) = g.encrypted_avatar_hash_hex
            && !enc_hash.trim().is_empty()
        {
            UnifiedChatAvatar::EncryptedMarmotAvatar {
                mls_group_id_hex: gid_lower.clone(),
                blob_hash_hex: enc_hash.clone(),
            }
        } else if let Some(ref url) = g.avatar_url
            && is_trusted_avatar_url(url)
        {
            UnifiedChatAvatar::ImageUrl(url.trim().to_string())
        } else if is_one_to_one {
            UnifiedChatAvatar::SingleUser(other_members[0].clone())
        } else if !other_members.is_empty() {
            UnifiedChatAvatar::MultiUser(other_members.iter().take(3).cloned().collect())
        } else {
            UnifiedChatAvatar::EncryptedMarmotAvatar {
                mls_group_id_hex: gid_lower.clone(),
                blob_hash_hex: String::new(),
            }
        };

        let msgs = msg_store.peek_entry(&g.mls_group_id_hex).unwrap_or_default();
        let last_read = read_map
            .get(&room_key)
            .copied()
            .unwrap_or(0);
        let valid_msgs: Vec<&DecryptedMarmotMessage> = msgs
            .iter()
            .filter(|m| {
                !m.is_content_scrubbed()
                    && !m.invalidated
                    && !m.expires_at.is_some_and(|exp| exp <= now)
            })
            .collect();
        let (deletions, latest_edits) = resolve_marmot_deletions_and_edits(&valid_msgs);

        let mut unread_count = 0u32;
        let mut unread_mention_count = 0u32;
        let mut latest_visible: Option<&DecryptedMarmotMessage> = None;

        for &m in &valid_msgs {
            let msg_key = m.event_id.to_ascii_lowercase();
            let deletion = deletions.get(&msg_key).copied();
            if is_visible_marmot_preview_kind(m.kind) {
                let replace = match latest_visible {
                    None => true,
                    Some(prev) => {
                        (
                            clamp_inbox_activity_ts(m.created_at, now),
                            m.event_id.as_str(),
                        ) >= (
                            clamp_inbox_activity_ts(prev.created_at, now),
                            prev.event_id.as_str(),
                        )
                    }
                };
                if replace {
                    latest_visible = Some(m);
                }
            }
            if deletion.is_none()
                && nostrblue_protocol::marmot_types::is_countable_marmot_unread_message(m, now)
                && !m.sender_pubkey_hex.eq_ignore_ascii_case(our_hex)
                && dms::is_countable_unread_ts_pub(m.created_at, last_read, now)
            {
                unread_count = unread_count.saturating_add(1);
                if marmot_message_mentions_pubkey(m, our_hex) {
                    unread_mention_count = unread_mention_count.saturating_add(1);
                }
            }
        }

        let (preview, preview_sender_pubkey, last_activity_ts) = if let Some(last) = latest_visible
        {
            let last_key = last.event_id.to_ascii_lowercase();
            let text = if let Some(del_kind) = deletions.get(&last_key).copied() {
                match del_kind {
                    MarmotDeletionKind::Author => "Message deleted by author".to_string(),
                    MarmotDeletionKind::Admin => "Message removed by admin".to_string(),
                }
            } else {
                let effective_content = latest_edits
                    .get(&last_key)
                    .map(|(_, _, c)| *c)
                    .unwrap_or(last.content.as_str());
                if last.kind == KIND_INNER_POLL {
                    format!("Poll: {}", sanitize_chat_preview(effective_content, 72))
                } else if !effective_content.trim().is_empty() {
                    sanitize_chat_preview(effective_content, 80)
                } else if last
                    .tags
                    .iter()
                    .any(|t| t.first().map(String::as_str) == Some("imeta"))
                {
                    "Encrypted attachment".to_string()
                } else {
                    "Encrypted message".to_string()
                }
            };
            (
                text,
                Some(last.sender_pubkey_hex.clone()),
                clamp_inbox_activity_ts(last.created_at, now),
            )
        } else if g.lifecycle == GroupLifecycle::Disbanded {
            ("This group has been disbanded".to_string(), None, 0)
        } else {
            ("End-to-end encrypted".to_string(), None, 0)
        };

        let has_draft = drafts
            .get(&room_key)
            .is_some_and(|d| !d.trim().is_empty());
        let has_pending_sends = nostrblue_core::lifecycle::MARMOT_PENDING_SENDS
            .resolve()
            .peek_entry(&g.mls_group_id_hex)
            .is_some_and(|list| !list.is_empty());

        let (preview, preview_sender_pubkey, unread_count, unread_mention_count) =
            if g.pending_confirmation {
                (
                    "Encrypted group invitation — tap to review".to_string(),
                    g.welcomer_pubkey_hex.clone(),
                    0,
                    0,
                )
            } else {
                (
                    preview,
                    preview_sender_pubkey,
                    unread_count,
                    unread_mention_count,
                )
            };

        rows.push(UnifiedChatRow {
            id: UnifiedChatId::Marmot(gid_lower.clone()),
            room_key,
            protocol: ChatFeedType::Marmot,
            bucket,
            title,
            preview,
            preview_sender_pubkey,
            avatar,
            last_activity_ts,
            unread_count,
            unread_mention_count,
            notification_mode,
            is_pinned,
            is_archived,
            is_pending_invite: g.pending_confirmation,
            is_post_quantum: g.shows_post_quantum_badge(),
            has_draft,
            has_pending_sends,
            target_route: route_paths::marmot_group(&gid_lower),
        });
    }

    for w in &welcomes {
        let wid = w.wrap_event_id.to_ascii_lowercase();
        let room_key = format!("mls:welcome:{wid}");
        let is_archived = prefs
            .archived_rooms
            .iter()
            .any(|k| k.eq_ignore_ascii_case(&room_key));
        let notification_mode = dms::room_notification_mode_peek(&room_key);
        let bucket = if is_archived {
            UnifiedChatBucket::Archived
        } else {
            UnifiedChatBucket::Requests
        };
        let title = if !w.group_name.trim().is_empty() {
            w.group_name.clone()
        } else {
            "Encrypted Group Invitation".to_string()
        };
        let preview = if w.is_rejoin {
            "Rejoin invitation — tap to confirm".to_string()
        } else {
            "Encrypted group invitation".to_string()
        };
        rows.push(UnifiedChatRow {
            id: UnifiedChatId::Marmot(format!("welcome:{wid}")),
            room_key,
            protocol: ChatFeedType::Marmot,
            bucket,
            title,
            preview,
            preview_sender_pubkey: (!w.sender_pubkey_hex.is_empty())
                .then(|| w.sender_pubkey_hex.clone()),
            avatar: UnifiedChatAvatar::EncryptedMarmotAvatar {
                mls_group_id_hex: w.info.mls_group_id_hex.clone(),
                blob_hash_hex: String::new(),
            },
            last_activity_ts: clamp_inbox_activity_ts(w.created_at, now),
            unread_count: 0,
            unread_mention_count: 0,
            notification_mode,
            is_pinned: false,
            is_archived,
            is_pending_invite: true,
            is_post_quantum: false,
            has_draft: false,
            has_pending_sends: false,
            target_route: route_paths::marmot(),
        });
    }

    rows
}

/// Synchronize [`UNIFIED_CHAT_INDEX`] and [`UNIFIED_CHAT_ROWS`] with the
/// current direct, Marmot, and (optional) spaces sources, dirtying ONLY rows
/// whose projected fields actually changed.
pub fn sync_unified_inbox() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let our_hex = auth_store::AUTH_STATE
        .peek()
        .pubkey
        .clone()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let prefs = dms::DM_PREFS.peek().clone();
    let read_map = dms::DM_LAST_READ.resolve().snapshot_entries();
    let drafts = dms::DM_DRAFTS.resolve().snapshot_entries();
    let deliveries = dms::DM_DELIVERY_STATUS.resolve().snapshot_entries();

    let now = crate::platform::timestamp::now_secs();
    let mut all_rows = build_direct_rows(&our_hex, &prefs, &drafts, &deliveries);
    all_rows.extend(build_marmot_rows(&our_hex, &prefs, &read_map, &drafts));
    all_rows.extend(crate::stores::social::spaces_inbox_bridge::build_spaces_rows(&prefs));

    let rows_store = UNIFIED_CHAT_ROWS.resolve();
    let mut active_ids: HashSet<UnifiedChatId> = HashSet::with_capacity(all_rows.len());
    let mut next_index: Vec<UnifiedChatIndexEntry> = Vec::with_capacity(all_rows.len());

    for mut row in all_rows {
        // Centrally enforce future-skew clamping across all inbox sources
        // (Direct DMs, Marmot groups, pending welcomes, and Spaces).
        row.last_activity_ts = clamp_inbox_activity_ts(row.last_activity_ts, now);
        let id = row.id.clone();
        active_ids.insert(id.clone());
        next_index.push(UnifiedChatIndexEntry {
            id: id.clone(),
            bucket: row.bucket,
            protocol: row.protocol,
            is_pinned: row.is_pinned,
            last_activity_ts: row.last_activity_ts,
        });
        if rows_store.peek_entry(&id).as_ref() != Some(&row) {
            rows_store.insert_entry(id, row);
        }
    }

    let existing_keys: Vec<UnifiedChatId> = rows_store
        .snapshot_entries()
        .into_keys()
        .filter(|k| !active_ids.contains(k))
        .collect();
    for stale in existing_keys {
        rows_store.remove_entry(&stale);
    }

    next_index.sort_compact_by(|a, b| {
        b.is_pinned
            .cmp(&a.is_pinned)
            .then_with(|| b.last_activity_ts.cmp(&a.last_activity_ts))
            .then_with(|| a.id.cmp(&b.id))
    });

    if *UNIFIED_CHAT_INDEX.peek() != next_index {
        *UNIFIED_CHAT_INDEX.write() = next_index;
    }
}

/// Subscribe to all reactive inbox sources (called inside `LayoutBackgroundWatchers`
/// so `sync_unified_inbox()` stays live without re-rendering `Layout`).
///
/// Intentionally does *not* subscribe to global `PROFILE_CACHE_VERSION`: on
/// non-DM routes (like Home), every prefetched author profile bumps that
/// counter, and unread badges / ordering never depend on profile names.
/// The `/dms` view subscribes to `PROFILE_CACHE_VERSION` locally while mounted.
pub fn track_unified_inbox_sources() {
    let _ = *dms::CONVERSATIONS_REVISION.read();
    let _ = dms::DM_PREFS.read();
    let _ = *dms::DM_UI_STATE_REVISION.read();
    let _ = MARMOT_GROUPS.read().len();
    let _ = MARMOT_PENDING_WELCOMES.read().len();
    let _ = *MARMOT_MESSAGES_REVISION.read();
    let _ = *crate::stores::social::spaces_inbox_bridge::SPACES_INBOX_REVISION.read();
    let _ = auth_store::AUTH_STATE.read().pubkey.as_deref();
    let _ = *wot_store::WOT_VERSION.read();
}

/// Clear the unified inbox projection signals on logout / account switch.
pub fn reset() {
    if dioxus::core::Runtime::try_current().is_some() {
        UNIFIED_CHAT_ROWS.resolve().clear_entries();
    }
    *UNIFIED_CHAT_INDEX.write() = Vec::new();
}

/// Authoritative unread badge count for `SidebarItem::Messages` and `/dms`,
/// respecting `enabled_chat_feeds` and `row_counts_for_badge`.
pub fn total_dms_badge_count() -> u32 {
    let enabled = dms::DM_PREFS.read().enabled_chat_feeds.clone();
    let index = UNIFIED_CHAT_INDEX.read();
    let rows_store = UNIFIED_CHAT_ROWS.resolve();
    let mut total = 0u32;
    for entry in index.iter() {
        if !enabled.contains(&entry.protocol) {
            continue;
        }
        if let Some(row) = rows_store.get_tracked(&entry.id) {
            total = total.saturating_add(row_counts_for_badge(&row));
        }
    }
    total
}

/// Authoritative unread badge count for `SidebarItem::Marmot` and `/marmot`,
/// using the exact same `row_counts_for_badge` predicate (no double-counting).
pub fn total_marmot_badge_count() -> u32 {
    let index = UNIFIED_CHAT_INDEX.read();
    let rows_store = UNIFIED_CHAT_ROWS.resolve();
    let mut total = 0u32;
    for entry in index.iter() {
        if entry.protocol != ChatFeedType::Marmot {
            continue;
        }
        if let Some(row) = rows_store.get_tracked(&entry.id) {
            total = total.saturating_add(row_counts_for_badge(&row));
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostrblue_protocol::marmot_types::{GroupLifecycle, MarmotGroupSummary};
    use nostrblue_protocol::messaging_types::ChatNotificationMode;

    fn sample_group(id: &str) -> MarmotGroupSummary {
        MarmotGroupSummary {
            mls_group_id_hex: id.to_string(),
            nostr_group_id_hex: "aa".repeat(32),
            past_nostr_group_ids: Vec::new(),
            name: "PQ Squad".to_string(),
            description: String::new(),
            admin_pubkeys: vec!["11".repeat(32)],
            relays: vec!["wss://relay.example.com".to_string()],
            epoch: 1,
            members: vec!["11".repeat(32), "22".repeat(32)],
            lifecycle: GroupLifecycle::Active,
            encrypted_media_v2: true,
            ciphersuite: 0x0020,
            is_post_quantum: true,
            retention_secs: 0,
            avatar_url: None,
            avatar_dim: None,
            avatar_thumbhash: None,
            encrypted_avatar_hash_hex: None,
            encrypted_avatar_media_type: None,
            encrypted_avatar_nonce_hex: None,
            blossom_endpoints: Vec::new(),
            can_disband: true,
            can_reinit_to_pq: false,
            is_device_group: false,
            is_removed: false,
            is_unrecoverable: false,
            pending_confirmation: false,
            welcomer_pubkey_hex: None,
            quarantined_reason: None,
            has_pending_commit: false,
            reinit_successor_group_id_hex: None,
            member_device_counts: Vec::new(),
        }
    }

    fn sample_msg(
        gid: &str,
        id: &str,
        sender: &str,
        ts: u64,
        mentions: Option<&str>,
    ) -> DecryptedMarmotMessage {
        let mut tags = Vec::new();
        if let Some(m) = mentions {
            tags.push(vec!["p".to_string(), m.to_string()]);
        }
        DecryptedMarmotMessage {
            event_id: id.to_string(),
            outer_event_id: format!("outer-{id}"),
            mls_group_id_hex: gid.to_string(),
            nostr_group_id_hex: "aa".repeat(32),
            sender_pubkey_hex: sender.to_string(),
            kind: KIND_INNER_CHAT_RUMOR,
            tags,
            content: "Hello **world**".to_string(),
            created_at: ts,
            epoch: 1,
            expires_at: None,
            retention_seconds: 0,
            moderation_grant: None,
            invalidated: false,
            origin_commit_id: None,
            media_secret_hex: None,
        }
    }

    #[test]
    fn unified_badges_respect_feed_toggles_and_notification_modes() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let rt = vdom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            let me = "11".repeat(32);
            let peer = "22".repeat(32);
            let now = crate::platform::timestamp::now_secs();
            auth_store::AUTH_STATE.write().pubkey = Some(me.clone());
            *dms::DM_PREFS.write() = dms::DmPrefsData::default();
            *MARMOT_GROUPS.write() = vec![sample_group("g1")];
            MARMOT_MESSAGES.resolve().insert_entry(
                "g1".to_string(),
                vec![
                    sample_msg("g1", "e1", &peer, now.saturating_sub(10), None),
                    sample_msg("g1", "e2", &peer, now.saturating_sub(5), Some(&me)),
                ],
            );

            sync_unified_inbox();
            // Marmot is opt-in by default, so `/dms` excludes it until enabled.
            assert_eq!(total_marmot_badge_count(), 2);
            assert_eq!(total_dms_badge_count(), 0);

            dms::DM_PREFS
                .write()
                .enabled_chat_feeds
                .push(ChatFeedType::Marmot);
            sync_unified_inbox();
            assert_eq!(total_marmot_badge_count(), 2);
            assert_eq!(total_dms_badge_count(), 2);

            // Switching to MentionsOnly must count only the 1 mention.
            dms::DM_PREFS
                .write()
                .room_notification_modes
                .insert(dms::mls_read_key("g1"), ChatNotificationMode::MentionsOnly);
            sync_unified_inbox();
            assert_eq!(total_marmot_badge_count(), 1);
            assert_eq!(total_dms_badge_count(), 1);

            // Disabling Marmot in `/dms` removes it from Messages badge while keeping Marmot badge.
            dms::DM_PREFS
                .write()
                .enabled_chat_feeds
                .retain(|f| *f != ChatFeedType::Marmot);
            sync_unified_inbox();
            assert_eq!(total_marmot_badge_count(), 1);
            assert_eq!(total_dms_badge_count(), 0);

            // Muting zeroes both.
            dms::DM_PREFS
                .write()
                .room_notification_modes
                .insert(dms::mls_read_key("g1"), ChatNotificationMode::Muted);
            sync_unified_inbox();
            assert_eq!(total_marmot_badge_count(), 0);
            assert_eq!(total_dms_badge_count(), 0);

            // Clean up
            reset();
            crate::stores::social::marmot_store::reset();
            dms::clear_caches();
            auth_store::AUTH_STATE.write().pubkey = None;
        });
    }

    #[test]
    fn marmot_avatar_url_rejects_ssrf_and_non_https_in_unified_rows() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let rt = vdom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            let me = "11".repeat(32);
            let prefs = dms::DmPrefsData::default();
            let empty_reads: HashMap<String, u64> = HashMap::new();
            let empty_drafts: HashMap<String, String> = HashMap::new();

            let trusted_base = crate::stores::blossom_store::DEFAULT_SERVER.trim_end_matches('/');
            let trusted_avatar_url = format!("{trusted_base}/group.webp");
            let fragment_avatar_url = format!("{trusted_base}/group.webp#frag");
            let mut safe_group = sample_group("g_safe");
            safe_group.avatar_url = Some(trusted_avatar_url.clone());

            let bad_urls: Vec<String> = vec![
                "http://cdn.example.com/group.webp".to_string(),
                "https://tracker.untrusted.example/group.webp".to_string(),
                fragment_avatar_url,
                "https://127.0.0.1/group.png".to_string(),
                "https://localhost/group.png".to_string(),
                "https://10.0.0.1/group.png".to_string(),
                "https://169.254.169.254/latest/meta-data".to_string(),
                "https://[::ffff:127.0.0.1]/group.png".to_string(),
                "https://user:pass@cdn.example.com/group.png".to_string(),
                "javascript:alert(1)".to_string(),
                "data:image/png;base64,AA==".to_string(),
            ];
            let mut groups = vec![safe_group];
            for (i, url) in bad_urls.iter().enumerate() {
                let mut g = sample_group(&format!("g_bad_{i}"));
                g.avatar_url = Some(url.clone());
                groups.push(g);
            }
            *MARMOT_GROUPS.write() = groups;

            let rows = build_marmot_rows(&me, &prefs, &empty_reads, &empty_drafts);
            let safe_row = rows
                .iter()
                .find(|r| r.id == UnifiedChatId::Marmot("g_safe".to_string()))
                .expect("safe row present");
            assert_eq!(
                safe_row.avatar,
                UnifiedChatAvatar::ImageUrl(trusted_avatar_url)
            );

            for (i, url) in bad_urls.iter().enumerate() {
                let bad_row = rows
                    .iter()
                    .find(|r| r.id == UnifiedChatId::Marmot(format!("g_bad_{i}")))
                    .expect("bad row present");
                assert!(
                    !matches!(bad_row.avatar, UnifiedChatAvatar::ImageUrl(_)),
                    "unsafe avatar_url {url} must not project to ImageUrl"
                );
            }
        });
    }

    #[test]
    fn deleted_and_edited_marmot_messages_never_leak_plaintext_or_inflate_unreads() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let rt = vdom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            let me = "11".repeat(32);
            let peer = "22".repeat(32);
            let admin = "33".repeat(32);
            let now = crate::platform::timestamp::now_secs();
            let prefs = dms::DmPrefsData::default();
            let empty_reads: HashMap<String, u64> = HashMap::new();
            let empty_drafts: HashMap<String, String> = HashMap::new();

            // Group 1: Author deletes a secret message (must scrub preview & exclude from unread).
            let orig_id_1 = "aa".repeat(32);
            let mut secret_msg = sample_msg("g_del_author", &orig_id_1, &peer, now - 20, Some(&me));
            secret_msg.content = "TOP SECRET PLAINTEXT".to_string();
            let mut author_del = sample_msg("g_del_author", &"ab".repeat(32), &peer, now - 10, None);
            author_del.kind = KIND_INNER_DELETE;
            author_del.content = String::new();
            author_del.tags = vec![vec!["e".to_string(), orig_id_1.clone()]];

            // Group 2: Admin removes a message with moderation_grant = Some(true).
            let orig_id_2 = "bb".repeat(32);
            let mut spam_msg = sample_msg("g_del_admin", &orig_id_2, &peer, now - 20, Some(&me));
            spam_msg.content = "SENSITIVE REMOVED TEXT".to_string();
            let mut admin_rem = sample_msg("g_del_admin", &"bc".repeat(32), &admin, now - 10, None);
            admin_rem.kind = KIND_INNER_ADMIN_REMOVE;
            admin_rem.moderation_grant = Some(true);
            admin_rem.content = r#"{"v":1,"action":"remove"}"#.to_string();
            admin_rem.tags = vec![vec!["e".to_string(), orig_id_2.clone()]];

            // Group 3: Author edits original plaintext (preview must reflect latest edit only;
            // unauthorized edit from another member must be ignored; unread stays 1).
            let orig_id_3 = "cc".repeat(32);
            let mut orig_msg = sample_msg("g_edit", &orig_id_3, &peer, now - 30, None);
            orig_msg.content = "SECRET TYPO ORIGINAL".to_string();
            let mut valid_edit = sample_msg("g_edit", &"cd".repeat(32), &peer, now - 20, None);
            valid_edit.kind = KIND_INNER_EDIT;
            valid_edit.content = "Clean edited message".to_string();
            valid_edit.tags = vec![vec!["e".to_string(), orig_id_3.clone()]];
            let mut forged_edit = sample_msg("g_edit", &"ce".repeat(32), &admin, now - 10, None);
            forged_edit.kind = KIND_INNER_EDIT;
            forged_edit.content = "FORGED HIJACK".to_string();
            forged_edit.tags = vec![vec!["e".to_string(), orig_id_3.clone()]];

            let mut pending_group = sample_group("g_pending");
            pending_group.pending_confirmation = true;
            pending_group.avatar_url = Some("https://tracker.evil.example/pixel.png".to_string());
            pending_group.welcomer_pubkey_hex = Some(peer.clone());

            *MARMOT_GROUPS.write() = vec![
                sample_group("g_del_author"),
                sample_group("g_del_admin"),
                sample_group("g_edit"),
                pending_group,
            ];
            let store = MARMOT_MESSAGES.resolve();
            store.insert_entry("g_del_author".to_string(), vec![secret_msg, author_del]);
            store.insert_entry("g_del_admin".to_string(), vec![spam_msg, admin_rem]);
            store.insert_entry(
                "g_edit".to_string(),
                vec![orig_msg, valid_edit, forged_edit],
            );
            store.insert_entry(
                "g_pending".to_string(),
                vec![sample_msg("g_pending", &"dd".repeat(32), &peer, now - 5, None)],
            );

            let rows = build_marmot_rows(&me, &prefs, &empty_reads, &empty_drafts);
            let r_pending = rows
                .iter()
                .find(|r| r.id == UnifiedChatId::Marmot("g_pending".to_string()))
                .unwrap();
            assert_eq!(r_pending.bucket, UnifiedChatBucket::Requests);
            assert!(r_pending.is_pending_invite);
            assert_eq!(r_pending.unread_count, 0);
            assert!(matches!(
                r_pending.avatar,
                UnifiedChatAvatar::EncryptedMarmotAvatar { .. }
            ));
            let r_author = rows
                .iter()
                .find(|r| r.id == UnifiedChatId::Marmot("g_del_author".to_string()))
                .unwrap();
            assert_eq!(r_author.preview, "Message deleted by author");
            assert!(!r_author.preview.contains("TOP SECRET"));
            assert_eq!(r_author.unread_count, 0);
            assert_eq!(r_author.unread_mention_count, 0);

            let r_admin = rows
                .iter()
                .find(|r| r.id == UnifiedChatId::Marmot("g_del_admin".to_string()))
                .unwrap();
            assert_eq!(r_admin.preview, "Message removed by admin");
            assert!(!r_admin.preview.contains("SENSITIVE"));
            assert_eq!(r_admin.unread_count, 0);
            assert_eq!(r_admin.unread_mention_count, 0);

            let r_edit = rows
                .iter()
                .find(|r| r.id == UnifiedChatId::Marmot("g_edit".to_string()))
                .unwrap();
            assert_eq!(r_edit.preview, "Clean edited message");
            assert!(!r_edit.preview.contains("SECRET TYPO"));
            assert!(!r_edit.preview.contains("FORGED"));
            assert_eq!(r_edit.unread_count, 1);

            store.clear_entries();
            *MARMOT_GROUPS.write() = Vec::new();
        });
    }

    #[test]
    fn future_dated_timestamps_are_clamped_across_all_inbox_sources() {
        use nostr::event::{EventBuilder, FinalizeEvent};
        use nostr::key::Keys;
        use nostr::types::Timestamp;
        use nostrblue_core::lifecycle::PendingMarmotWelcome;
        use nostrblue_protocol::marmot_types::MarmotPendingWelcomeInfo;

        let vdom = VirtualDom::new(|| rsx! { div {} });
        let rt = vdom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            let now = crate::platform::timestamp::now_secs();
            let future_ts = now.saturating_add(10_000_000);
            let max_allowed = now.saturating_add(dms::MAX_CURSOR_FUTURE_SKEW_SECS);
            let me_keys = Keys::generate();
            let peer_keys = Keys::generate();
            let me = me_keys.public_key().to_hex();
            let peer = peer_keys.public_key().to_hex();

            auth_store::AUTH_STATE.write().pubkey = Some(me.clone());
            let mut prefs = dms::DmPrefsData::default();
            prefs.enabled_chat_feeds.push(ChatFeedType::Nip29);
            prefs.enabled_chat_feeds.push(ChatFeedType::Nip28);
            *dms::DM_PREFS.write() = prefs;

            // 1. Future-dated Direct DM
            let future_dm = EventBuilder::new(nostr::event::Kind::EncryptedDirectMessage, "x?iv=AA==")
                .custom_created_at(Timestamp::from(future_ts))
                .finalize(&peer_keys)
                .unwrap();
            dms::upsert_message(
                dms::ConversationMessage::Nip04 { event: future_dm },
                peer.clone(),
            );

            // 2. Future-dated Marmot group message
            *MARMOT_GROUPS.write() = vec![sample_group("g_future")];
            MARMOT_MESSAGES.resolve().insert_entry(
                "g_future".to_string(),
                vec![sample_msg("g_future", &"ef".repeat(32), &peer, future_ts, None)],
            );

            // 3. Future-dated Marmot pending welcome
            *MARMOT_PENDING_WELCOMES.write() = vec![PendingMarmotWelcome::from(
                MarmotPendingWelcomeInfo {
                    welcome_id_hex: "aa".repeat(32),
                    mls_group_id_hex: "cc".repeat(32),
                    group_name: "Future Invite".to_string(),
                    group_description: String::new(),
                    welcomer_pubkey_hex: Some(peer.clone()),
                    relays: vec!["wss://relay.example.com".to_string()],
                    ciphersuite: 0x0001,
                    is_post_quantum: false,
                    requires_ratchet_tree_fetch: false,
                    ratchet_tree_urls: Vec::new(),
                    ratchet_tree_sha256_hex: None,
                    ratchet_tree_size: None,
                    is_rejoin: false,
                    created_at: future_ts,
                },
            )];

            // 4. Future-dated Spaces (NIP-29 & NIP-28)
            *crate::stores::social::spaces_inbox_bridge::SPACES_INBOX_GROUPS.write() = vec![
                crate::stores::social::spaces_inbox_bridge::Nip29InboxGroup {
                    relay_url: "wss://groups.example.com".to_string(),
                    group_id: "future-room".to_string(),
                    name: "Future Group".to_string(),
                    picture: None,
                    last_activity_ts: future_ts,
                    last_preview: "from the year 2030".to_string(),
                    last_sender_pubkey: Some(peer.clone()),
                    unread_count: 0,
                },
            ];
            *crate::stores::social::spaces_inbox_bridge::SPACES_INBOX_CHANNELS.write() = vec![
                crate::stores::social::spaces_inbox_bridge::Nip28InboxChannel {
                    channel_id: "ee".repeat(32),
                    name: "Future Channel".to_string(),
                    picture: None,
                    last_activity_ts: future_ts,
                    last_preview: "from the future".to_string(),
                    last_sender_pubkey: Some(peer.clone()),
                    unread_count: 0,
                },
            ];

            sync_unified_inbox();
            let index = UNIFIED_CHAT_INDEX.peek().clone();
            assert_eq!(index.len(), 5, "all 5 sources should project into unified inbox");
            for entry in &index {
                assert!(
                    entry.last_activity_ts <= max_allowed.saturating_add(5),
                    "entry {:?} had unclamped future timestamp {} (max {})",
                    entry.id,
                    entry.last_activity_ts,
                    max_allowed
                );
            }

            // Clean up global state
            reset();
            crate::stores::social::spaces_inbox_bridge::reset();
            MARMOT_MESSAGES.resolve().clear_entries();
            *MARMOT_GROUPS.write() = Vec::new();
            *MARMOT_PENDING_WELCOMES.write() = Vec::new();
            dms::clear_caches();
            auth_store::AUTH_STATE.write().pubkey = None;
        });
    }

    #[test]
    fn w2_p1_14_and_phase_0_2_direct_rows_filter_expired_and_count_group_mentions() {
        use nostr::event::{EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, Kind, Tag};
        use nostr::key::Keys;
        use nostr::nips::nip19::ToBech32;
        use nostr::types::Timestamp;

        let vdom = VirtualDom::new(|| rsx! { div {} });
        let rt = vdom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            dms::clear_caches();
            let now = crate::platform::timestamp::now_secs();
            let me = Keys::generate();
            let alice = Keys::generate();
            let bob = Keys::generate();
            let me_hex = me.public_key().to_hex();
            let me_npub = me.public_key().to_bech32().unwrap();
            let alice_hex = alice.public_key().to_hex();
            let bob_hex = bob.public_key().to_hex();
            auth_store::AUTH_STATE.write().pubkey = Some(me_hex.clone());

            let wrap_stub = EventBuilder::new(Kind::GiftWrap, "w")
                .finalize(&Keys::generate())
                .unwrap();

            // 1. Expired-only 1:1 thread must be omitted from direct rows entirely.
            let mut exp_rumor = EventBuilder::new(Kind::PrivateDirectMessage, "expired secret")
                .tag(Tag::public_key(me.public_key()))
                .tag(Tag::expiration(Timestamp::from(1)))
                .custom_created_at(Timestamp::from(now.saturating_sub(5)))
                .finalize_unsigned(alice.public_key());
            exp_rumor.ensure_id();
            let exp_msg = dms::ConversationMessage::Nip17 {
                gift_wrap: wrap_stub.clone(),
                rumor: exp_rumor,
                sender: alice.public_key(),
            };
            let mut exp_convo =
                dms::Conversation::new_for_key(alice_hex.clone(), vec![alice_hex.clone()], None);
            exp_convo.messages.push(exp_msg.clone());
            exp_convo.unread_count = 1;
            dms::CONVERSATIONS
                .resolve()
                .insert_entry(alice_hex.clone(), exp_convo);
            dms::DECRYPTED_BY_PARTNER.resolve().insert_entry(
                alice_hex.clone(),
                vec![(
                    exp_msg,
                    dms::DecryptedMessageBody::Plaintext("expired secret".into()),
                )],
            );

            // 2. Group DM with 1 non-mention + 1 explicit `nostr:npub1…` mention
            //    must compute `unread_count == 2` and `unread_mention_count == 1`.
            let mut peers = vec![alice_hex.clone(), bob_hex.clone()];
            peers.sort();
            let group_key = peers.join(",");
            let mut g_plain = EventBuilder::new(Kind::PrivateDirectMessage, "general chatter")
                .tag(Tag::public_key(me.public_key()))
                .tag(Tag::public_key(bob.public_key()))
                .custom_created_at(Timestamp::from(now.saturating_sub(20)))
                .finalize_unsigned(alice.public_key());
            g_plain.ensure_id();
            let mut g_mention = EventBuilder::new(
                Kind::PrivateDirectMessage,
                format!("hey nostr:{me_npub} urgent"),
            )
            .tag(Tag::public_key(me.public_key()))
            .tag(Tag::public_key(alice.public_key()))
            .custom_created_at(Timestamp::from(now.saturating_sub(10)))
            .finalize_unsigned(bob.public_key());
            g_mention.ensure_id();

            let mut group_convo =
                dms::Conversation::new_for_key(group_key.clone(), peers, Some("Team".into()));
            group_convo.messages.push(dms::ConversationMessage::Nip17 {
                gift_wrap: wrap_stub.clone(),
                rumor: g_plain,
                sender: alice.public_key(),
            });
            group_convo.messages.push(dms::ConversationMessage::Nip17 {
                gift_wrap: wrap_stub,
                rumor: g_mention,
                sender: bob.public_key(),
            });
            group_convo.unread_count = 2;
            dms::CONVERSATIONS
                .resolve()
                .insert_entry(group_key.clone(), group_convo);

            let prefs = dms::DmPrefsData::default();
            let rows = build_direct_rows(&me_hex, &prefs, &HashMap::new(), &HashMap::new());
            assert!(
                rows.iter()
                    .all(|r| r.id != UnifiedChatId::Direct(alice_hex.clone())),
                "expired-only DM conversation must be excluded from sidebar rows"
            );
            let g_row = rows
                .iter()
                .find(|r| r.id == UnifiedChatId::Direct(group_key.clone()))
                .expect("group DM row");
            assert_eq!(g_row.unread_count, 2);
            assert_eq!(
                g_row.unread_mention_count, 1,
                "NIP-17 group DM must count explicit mentions for MentionsOnly badge"
            );

            dms::clear_caches();
            auth_store::AUTH_STATE.write().pubkey = None;
        });
    }
}
