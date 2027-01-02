//! Fast pure full-text search helpers for decrypted NIP-17 / NIP-04 direct messages.
//!
//! Searches decrypted message text, kind-15 attachment metadata (`alt`, `summary`,
//! `filename`, `file-type`), group subjects, and partner display names / NIP-05 /
//! `npub1…` identifiers using case-insensitive multi-token AND matching.

use super::{
    ConversationMessage, DecryptedMessageBody, CONVERSATIONS, DECRYPTED_BY_PARTNER,
};
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::profiles;
use nostr::nips::nip19::ToBech32;
use nostr::prelude::{EventId, PublicKey};
use nostrblue_protocol::CompactSortExt;
use std::collections::HashMap;

/// A single search hit across decrypted direct messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmMessageSearchHit {
    /// Canonical conversation key (`peer_hex` or comma-joined sorted peer hexes).
    pub conversation_key: String,
    /// Matching message's rumor/event ID, or `None` for an empty conversation
    /// matched solely by partner/subject metadata.
    pub message_id: Option<EventId>,
    /// Message timestamp in unix seconds (used for recency sorting).
    pub created_at: u64,
    /// Verified sender pubkey hex (empty for metadata-only hits with no messages).
    pub sender_hex: String,
    /// UTF-8 safe preview snippet centered around the first matching token.
    pub snippet: String,
    /// `true` when at least one query token matched the message body or kind-15
    /// attachment metadata; `false` when the match came solely from partner/room metadata.
    pub matched_message_body: bool,
}

/// Pure conversation metadata supplied to [`search_all_decrypted_dms`] so global
/// search can match partner names, NIP-05 handles, npubs, and group subjects
/// without depending on reactive UI stores.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DmSearchConversationMeta {
    pub display_name: String,
    pub subject: Option<String>,
    /// Extra searchable partner tokens (display names, NIP-05 addresses, `npub1…`, hex pubkeys).
    pub participant_labels: Vec<String>,
}

fn tokenize_query(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(|tok| tok.to_lowercase())
        .filter(|tok| !tok.is_empty())
        .collect()
}

fn build_message_searchable_text(
    msg: &ConversationMessage,
    body: &DecryptedMessageBody,
) -> (String, String) {
    let mut parts: Vec<String> = Vec::new();
    let mut display_primary: Option<String> = None;

    if let Some(att) = msg.encrypted_file_attachment() {
        if let Some(summary) = att.summary.as_ref().filter(|s| !s.trim().is_empty()) {
            display_primary.get_or_insert_with(|| summary.clone());
            parts.push(summary.clone());
        }
        if let Some(alt) = att.alt.as_ref().filter(|s| !s.trim().is_empty()) {
            display_primary.get_or_insert_with(|| alt.clone());
            parts.push(alt.clone());
        }
        if let Some(fname) = att.filename.as_ref().filter(|s| !s.trim().is_empty()) {
            display_primary.get_or_insert_with(|| fname.clone());
            parts.push(fname.clone());
        }
        if !att.file_type.trim().is_empty() {
            parts.push(att.file_type);
        }
    }

    if let Some(plain) = body.as_plaintext() {
        let trimmed = plain.trim();
        if !trimmed.is_empty() {
            if display_primary.is_none() {
                display_primary = Some(trimmed.to_string());
            }
            if !parts.iter().any(|p| p == trimmed) {
                parts.push(trimmed.to_string());
            }
        }
    }

    let combined = parts.join(" ");
    let snippet_source = display_primary.unwrap_or_else(|| combined.clone());
    (combined, snippet_source)
}

/// Extract a UTF-8 safe snippet of at most `max_chars` characters centered
/// around the first case-insensitive occurrence of `first_token_lower`.
fn extract_match_snippet(text: &str, first_token_lower: &str, max_chars: usize) -> String {
    let normalized: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let chars: Vec<char> = normalized.chars().collect();
    if chars.len() <= max_chars {
        return normalized;
    }
    let lowered = normalized.to_lowercase();
    let match_char_idx = if !first_token_lower.is_empty()
        && let Some(byte_pos) = lowered.find(first_token_lower)
    {
        lowered[..byte_pos].chars().count().min(chars.len())
    } else {
        0
    };
    let half = max_chars / 2;
    let start = match_char_idx.saturating_sub(half);
    let end = (start + max_chars).min(chars.len());
    let start = end.saturating_sub(max_chars);
    let slice: String = chars[start..end].iter().collect();
    match (start > 0, end < chars.len()) {
        (true, true) => format!("…{slice}…"),
        (true, false) => format!("…{slice}"),
        (false, true) => format!("{slice}…"),
        (false, false) => slice,
    }
}

/// Search decrypted messages within a single conversation.
///
/// Matches case-insensitively with multi-token AND semantics across plaintext
/// bodies and NIP-17 kind-15 `alt`, `summary`, `filename`, and `file-type`
/// metadata. Returns hits in chronological order (matching the timeline).
pub fn search_conversation_messages(
    conversation_key: &str,
    messages: &[(ConversationMessage, DecryptedMessageBody)],
    query: &str,
) -> Vec<DmMessageSearchHit> {
    let tokens = tokenize_query(query);
    if tokens.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for (msg, body) in messages {
        if msg.is_expired() {
            continue;
        }
        let (haystack, snippet_src) = build_message_searchable_text(msg, body);
        if haystack.is_empty() {
            continue;
        }
        let haystack_lower = haystack.to_lowercase();
        if tokens.iter().all(|tok| haystack_lower.contains(tok.as_str())) {
            let snippet = extract_match_snippet(&snippet_src, &tokens[0], 96);
            hits.push(DmMessageSearchHit {
                conversation_key: conversation_key.to_string(),
                message_id: Some(msg.id()),
                created_at: msg.created_at().as_secs(),
                sender_hex: msg.sender().to_hex(),
                snippet,
                matched_message_body: true,
            });
        }
    }
    hits
}

fn build_meta_haystack(conversation_key: &str, meta: &DmSearchConversationMeta) -> String {
    let mut parts = Vec::with_capacity(meta.participant_labels.len() + 3);
    parts.push(conversation_key.to_lowercase());
    if !meta.display_name.trim().is_empty() {
        parts.push(meta.display_name.to_lowercase());
    }
    if let Some(ref subj) = meta.subject
        && !subj.trim().is_empty()
    {
        parts.push(subj.to_lowercase());
    }
    for label in &meta.participant_labels {
        if !label.trim().is_empty() {
            parts.push(label.to_lowercase());
        }
    }
    parts.join(" ")
}

/// Search across all decrypted DM conversations (message text, kind-15
/// `alt`/`summary`/`filename` captions, group subjects, and partner
/// names/NIP-05/npubs) using case-insensitive multi-token AND matching.
///
/// Results are sorted newest-first, prioritizing message-body matches over
/// conversation-metadata-only matches.
pub type DecryptedConversationSearchInput = (
    String,
    Vec<(ConversationMessage, DecryptedMessageBody)>,
    DmSearchConversationMeta,
);

pub fn search_all_decrypted_dms(
    conversations: &[DecryptedConversationSearchInput],
    query: &str,
) -> Vec<DmMessageSearchHit> {
    let tokens = tokenize_query(query);
    if tokens.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for (convo_key, messages, meta) in conversations {
        let meta_lower = build_meta_haystack(convo_key, meta);
        let mut matched_any_msg = false;

        for (msg, body) in messages {
            if msg.is_expired() {
                continue;
            }
            let (haystack, snippet_src) = build_message_searchable_text(msg, body);
            if haystack.is_empty() {
                continue;
            }
            let haystack_lower = haystack.to_lowercase();
            let any_token_in_msg = tokens.iter().any(|tok| haystack_lower.contains(tok.as_str()));
            if !any_token_in_msg {
                continue;
            }
            let all_matched = tokens
                .iter()
                .all(|tok| haystack_lower.contains(tok.as_str()) || meta_lower.contains(tok.as_str()));
            if all_matched {
                matched_any_msg = true;
                let snippet_tok = tokens
                    .iter()
                    .find(|tok| haystack_lower.contains(tok.as_str()))
                    .map(String::as_str)
                    .unwrap_or(&tokens[0]);
                let snippet = extract_match_snippet(&snippet_src, snippet_tok, 96);
                hits.push(DmMessageSearchHit {
                    conversation_key: convo_key.clone(),
                    message_id: Some(msg.id()),
                    created_at: msg.created_at().as_secs(),
                    sender_hex: msg.sender().to_hex(),
                    snippet,
                    matched_message_body: true,
                });
            }
        }

        if !matched_any_msg
            && tokens.iter().all(|tok| meta_lower.contains(tok.as_str()))
        {
            let latest = messages.iter().rev().find(|(m, _)| !m.is_expired());
            let (message_id, created_at, sender_hex, snippet) = match latest {
                Some((msg, body)) => {
                    let (_, snippet_src) = build_message_searchable_text(msg, body);
                    let snip = if snippet_src.is_empty() {
                        meta.display_name.clone()
                    } else {
                        extract_match_snippet(&snippet_src, "", 96)
                    };
                    (
                        Some(msg.id()),
                        msg.created_at().as_secs(),
                        msg.sender().to_hex(),
                        snip,
                    )
                }
                None => (
                    None,
                    0,
                    String::new(),
                    meta.display_name.clone(),
                ),
            };
            hits.push(DmMessageSearchHit {
                conversation_key: convo_key.clone(),
                message_id,
                created_at,
                sender_hex,
                snippet,
                matched_message_body: false,
            });
        }
    }

    hits.sort_compact_by(|a, b| {
        b.matched_message_body
            .cmp(&a.matched_message_body)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.conversation_key.cmp(&b.conversation_key))
    });
    hits
}

/// Snapshot all loaded DM conversations (`CONVERSATIONS` + `DECRYPTED_BY_PARTNER`
/// + cached partner profiles/npubs) and run [`search_all_decrypted_dms`].
///
/// Because NIP-17 rumors are already plaintext once unwrapped in `CONVERSATIONS`,
/// this searches every synced NIP-17 thread even before the user opens it, as
/// well as every already-decrypted NIP-04 thread.
pub fn search_loaded_decrypted_dms(query: &str) -> Vec<DmMessageSearchHit> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    let convos = CONVERSATIONS.resolve().snapshot_entries();
    let decrypted_store = DECRYPTED_BY_PARTNER.resolve();
    let mut dataset = Vec::with_capacity(convos.len());

    for (convo_key, convo) in convos {
        let decrypted_entries = decrypted_store
            .peek_entry(&convo_key)
            .unwrap_or_default();
        let decrypted_by_id: HashMap<EventId, DecryptedMessageBody> = decrypted_entries
            .into_iter()
            .map(|(m, b)| (m.id(), b))
            .collect();

        let mut msgs: Vec<(ConversationMessage, DecryptedMessageBody)> =
            Vec::with_capacity(convo.messages.len());
        for msg in convo.messages {
            if msg.is_expired() {
                continue;
            }
            let body = if let Some(existing) = decrypted_by_id.get(&msg.id()) {
                existing.clone()
            } else if let ConversationMessage::Nip17 { ref rumor, .. } = msg {
                if rumor.kind.as_u16()
                    == nostrblue_protocol::nip17_media::KIND_ENCRYPTED_FILE_MESSAGE
                {
                    let label = msg
                        .encrypted_file_attachment()
                        .and_then(|att| att.summary.or(att.alt).or(att.filename))
                        .unwrap_or_default();
                    DecryptedMessageBody::Plaintext(label)
                } else {
                    DecryptedMessageBody::Plaintext(rumor.content.clone())
                }
            } else {
                // Unopened NIP-04 ciphertext is not searchable until decrypted.
                continue;
            };
            msgs.push((msg, body));
        }

        let mut participant_labels = Vec::new();
        let mut display_names = Vec::new();
        for peer_hex in &convo.participants {
            participant_labels.push(peer_hex.clone());
            if let Ok(pk) = PublicKey::parse(peer_hex)
                && let Ok(npub) = pk.to_bech32()
            {
                participant_labels.push(npub);
            }
            if let Some(prof) = profiles::get_cached_profile(peer_hex) {
                let name = prof.get_display_name();
                if !name.trim().is_empty() {
                    display_names.push(name.clone());
                    participant_labels.push(name);
                }
                if let Some(ref nip05) = prof.nip05
                    && !nip05.trim().is_empty()
                {
                    participant_labels.push(nip05.clone());
                }
            }
        }
        let display_name = if let Some(ref subj) = convo.subject
            && !subj.trim().is_empty()
        {
            subj.clone()
        } else if !display_names.is_empty() {
            display_names.join(", ")
        } else {
            convo_key.clone()
        };

        dataset.push((
            convo_key,
            msgs,
            DmSearchConversationMeta {
                display_name,
                subject: convo.subject,
                participant_labels,
            },
        ));
    }

    search_all_decrypted_dms(&dataset, query)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, Kind, Tag};
    use nostr::key::Keys;
    use nostr::types::Timestamp;
    use nostrblue_protocol::nip17_media::{
        build_nip17_file_tags_with_options, encrypt_nip17_file, Nip17FileTagOptions,
        KIND_ENCRYPTED_FILE_MESSAGE,
    };

    fn make_text_msg(sender: &Keys, text: &str, ts: u64) -> (ConversationMessage, DecryptedMessageBody) {
        let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, text)
            .custom_created_at(Timestamp::from(ts))
            .finalize_unsigned(sender.public_key());
        rumor.ensure_id();
        let wrap = EventBuilder::new(Kind::GiftWrap, "wrap")
            .finalize(&Keys::generate())
            .unwrap();
        (
            ConversationMessage::Nip17 {
                gift_wrap: wrap,
                rumor,
                sender: sender.public_key(),
            },
            DecryptedMessageBody::Plaintext(text.to_string()),
        )
    }

    fn make_file_msg(
        sender: &Keys,
        ts: u64,
        alt: Option<&str>,
        summary: Option<&str>,
        filename: Option<&str>,
    ) -> (ConversationMessage, DecryptedMessageBody) {
        let enc = encrypt_nip17_file(b"encrypted media").unwrap();
        let tags = build_nip17_file_tags_with_options(
            "application/pdf",
            &enc,
            &Nip17FileTagOptions {
                alt,
                summary,
                filename,
                ..Default::default()
            },
        );
        let mut rumor = EventBuilder::new(
            Kind::Custom(KIND_ENCRYPTED_FILE_MESSAGE),
            "https://blossom.example/blob",
        )
        .tags(tags)
        .custom_created_at(Timestamp::from(ts))
        .finalize_unsigned(sender.public_key());
        rumor.ensure_id();
        let wrap = EventBuilder::new(Kind::GiftWrap, "wrap")
            .finalize(&Keys::generate())
            .unwrap();
        (
            ConversationMessage::Nip17 {
                gift_wrap: wrap,
                rumor,
                sender: sender.public_key(),
            },
            DecryptedMessageBody::Plaintext("[Encrypted attachment: application/pdf]".to_string()),
        )
    }

    #[test]
    fn search_conversation_messages_supports_multi_token_and_and_kind15_captions() {
        let alice = Keys::generate();
        let m1 = make_text_msg(&alice, "Let's meet at the Bitcoin Park tomorrow!", 100);
        let m2 = make_text_msg(&alice, "Coffee at noon sounds great", 200);
        let m3 = make_file_msg(
            &alice,
            300,
            Some("Architecture diagram for Cashu mint"),
            Some("Q4 Budget Summary"),
            Some("quarterly-invoice-2026.pdf"),
        );
        let msgs = vec![m1.clone(), m2, m3.clone()];

        // Case-insensitive multi-token AND match on text
        let hits = search_conversation_messages("alice", &msgs, "BITCOIN tomorrow");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_id, Some(m1.0.id()));
        assert!(hits[0].matched_message_body);

        // Multi-token AND misses when one token is absent
        assert!(search_conversation_messages("alice", &msgs, "bitcoin coffee").is_empty());

        // Matches kind-15 `alt`, `summary`, and `filename`
        let hit_alt = search_conversation_messages("alice", &msgs, "cashu diagram");
        assert_eq!(hit_alt.len(), 1);
        assert_eq!(hit_alt[0].message_id, Some(m3.0.id()));

        let hit_summary = search_conversation_messages("alice", &msgs, "budget summary");
        assert_eq!(hit_summary.len(), 1);
        assert_eq!(hit_summary[0].message_id, Some(m3.0.id()));

        let hit_filename = search_conversation_messages("alice", &msgs, "invoice-2026.pdf");
        assert_eq!(hit_filename.len(), 1);
        assert_eq!(hit_filename[0].message_id, Some(m3.0.id()));

        // Empty/whitespace query returns empty
        assert!(search_conversation_messages("alice", &msgs, "   ").is_empty());
    }

    #[test]
    fn search_all_decrypted_dms_matches_partner_names_npubs_and_cross_token_queries() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let alice_hex = alice.public_key().to_hex();
        let alice_npub = alice.public_key().to_bech32().unwrap();
        let bob_hex = bob.public_key().to_hex();

        let a_msg1 = make_text_msg(&alice, "Sending the lightning invoice now", 500);
        let b_msg1 = make_text_msg(&bob, "See you at the conference!", 600);

        let dataset = vec![
            (
                alice_hex.clone(),
                vec![a_msg1.clone()],
                DmSearchConversationMeta {
                    display_name: "Alice Nakamoto".to_string(),
                    subject: None,
                    participant_labels: vec![
                        "Alice Nakamoto".to_string(),
                        "alice@example.com".to_string(),
                        alice_npub.clone(),
                    ],
                },
            ),
            (
                bob_hex.clone(),
                vec![b_msg1.clone()],
                DmSearchConversationMeta {
                    display_name: "Bob Builder".to_string(),
                    subject: None,
                    participant_labels: vec!["Bob Builder".to_string()],
                },
            ),
        ];

        // Cross-field multi-token AND: partner name + message keyword
        let cross = search_all_decrypted_dms(&dataset, "alice invoice");
        assert_eq!(cross.len(), 1);
        assert_eq!(cross[0].conversation_key, alice_hex);
        assert_eq!(cross[0].message_id, Some(a_msg1.0.id()));
        assert!(cross[0].matched_message_body);

        // Partner npub lookup
        let by_npub = search_all_decrypted_dms(&dataset, &alice_npub[..18]);
        assert_eq!(by_npub.len(), 1);
        assert_eq!(by_npub[0].conversation_key, alice_hex);
        assert!(!by_npub[0].matched_message_body);

        // Message-only lookup finds Bob's message
        let by_msg = search_all_decrypted_dms(&dataset, "conference");
        assert_eq!(by_msg.len(), 1);
        assert_eq!(by_msg[0].conversation_key, bob_hex);
        assert_eq!(by_msg[0].message_id, Some(b_msg1.0.id()));
    }

    #[test]
    fn search_skips_expired_messages_and_handles_multibyte_utf8_snippets() {
        let alice = Keys::generate();
        let mut expired_rumor = EventBuilder::new(Kind::PrivateDirectMessage, "expired secret")
            .tags([Tag::custom("expiration", ["1"])])
            .custom_created_at(Timestamp::from(10))
            .finalize_unsigned(alice.public_key());
        expired_rumor.ensure_id();
        let wrap = EventBuilder::new(Kind::GiftWrap, "w")
            .finalize(&Keys::generate())
            .unwrap();
        let expired_msg = (
            ConversationMessage::Nip17 {
                gift_wrap: wrap,
                rumor: expired_rumor,
                sender: alice.public_key(),
            },
            DecryptedMessageBody::Plaintext("expired secret".to_string()),
        );

        let long_utf8 = format!("{} 🚀 İstanbul cafe {}", "αβγδε".repeat(30), "日本語".repeat(20));
        let live_msg = make_text_msg(&alice, &long_utf8, 1000);

        let hits = search_conversation_messages("alice", &[expired_msg, live_msg], "secret");
        assert!(hits.is_empty(), "expired NIP-40 messages must never appear in search hits");

        let utf8_hits = search_conversation_messages(
            "alice",
            &[make_text_msg(&alice, &long_utf8, 1000)],
            "cafe",
        );
        assert_eq!(utf8_hits.len(), 1);
        assert!(utf8_hits[0].snippet.contains("cafe"));
    }
}
