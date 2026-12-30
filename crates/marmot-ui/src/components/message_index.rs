//! Pure indexing and presentation helpers for decrypted Marmot MLS group
//! events (`kind 9`, `1111`, `7`, `1009`, `5`, `4891`, `1068`, `1018`,
//! `1984`, `1985`, `1210`, and unknown inner kinds).

use std::collections::{HashMap, HashSet};

use nostrblue_protocol::CompactSortExt;
use nostrblue_protocol::marmot_media::{MarmotMediaAttachment, parse_imeta_tag};
use nostrblue_protocol::marmot_types::{
    DecryptedMarmotMessage, KIND_INNER_ADMIN_REMOVE, KIND_INNER_CHAT_RUMOR, KIND_INNER_DELETE,
    KIND_INNER_EDIT, KIND_INNER_POLL, KIND_INNER_POLL_RESPONSE, KIND_INNER_REACTION,
    KIND_INNER_REPORT, KIND_INNER_REVIEW, KIND_INNER_SYSTEM, KIND_INNER_THREAD_REPLY,
    MarmotGroupSummary,
};
use nostrblue_protocol::messaging_types::sanitize_chat_preview;
use serde::{Deserialize, Serialize};

/// Exact NIP-32 label namespace used by `cgka_traits::reporting` for `kind 1985` report reviews.
pub const REPORT_REVIEW_NAMESPACE: &str = "marmot.report-review.v1";

/// Exact versioned JSON payload used by `cgka_traits::reporting` for `kind 4891` admin removals.
pub const ADMIN_REMOVE_CONTENT_V1: &str = r#"{"v":1,"action":"remove"}"#;

/// NIP-56 report categories matching `cgka_traits::reporting::ReportReason` byte-for-byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReportReason {
    Nudity,
    Malware,
    Profanity,
    Illegal,
    Spam,
    Impersonation,
    Other,
}

impl ReportReason {
    pub const ALL: &'static [Self] = &[
        Self::Spam,
        Self::Nudity,
        Self::Profanity,
        Self::Impersonation,
        Self::Malware,
        Self::Illegal,
        Self::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nudity => "nudity",
            Self::Malware => "malware",
            Self::Profanity => "profanity",
            Self::Illegal => "illegal",
            Self::Spam => "spam",
            Self::Impersonation => "impersonation",
            Self::Other => "other",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Nudity => "Nudity",
            Self::Malware => "Malware",
            Self::Profanity => "Profanity",
            Self::Illegal => "Illegal",
            Self::Spam => "Spam",
            Self::Impersonation => "Impersonation",
            Self::Other => "Other",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "nudity" => Self::Nudity,
            "malware" => Self::Malware,
            "profanity" => Self::Profanity,
            "illegal" => Self::Illegal,
            "spam" => Self::Spam,
            "impersonation" => Self::Impersonation,
            "other" => Self::Other,
            _ => return None,
        })
    }
}

/// Strict 64-char lowercase hex validator matching `cgka_traits::reporting::event_id_is_valid`.
pub fn event_id_is_valid(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReportReference<'a> {
    pub target: &'a str,
    pub author: &'a str,
    pub reason: ReportReason,
}

fn one_tag<'a>(tags: &'a [Vec<String>], name: &str) -> Option<&'a [String]> {
    let mut matching = tags
        .iter()
        .filter(|tag| tag.first().is_some_and(|v| v == name));
    let tag = matching.next()?;
    matching.next().is_none().then_some(tag.as_slice())
}

fn event_targets(tags: &[Vec<String>]) -> Option<Vec<String>> {
    tags.iter()
        .filter(|tag| tag.first().is_some_and(|t| t == "e"))
        .map(|tag| tag.get(1).filter(|id| event_id_is_valid(id)).cloned())
        .collect()
}

/// Parse a `kind 1984` group report matching `cgka_traits::reporting::parse_report`.
pub fn parse_report<'a>(tags: &'a [Vec<String>], _content: &str) -> Option<ReportReference<'a>> {
    let event = one_tag(tags, "e")?;
    let target = event.get(1)?.as_str();
    let author = one_tag(tags, "p")?.get(1)?.as_str();
    let reason = ReportReason::parse(event.get(2)?)?;
    (event_id_is_valid(target) && event_id_is_valid(author)).then_some(ReportReference {
        target,
        author,
        reason,
    })
}

/// Build wire tags for a `kind 1984` group report matching `cgka_traits::reporting`.
pub fn build_report_tags(
    target_event_id: &str,
    target_author_pubkey: &str,
    reason: ReportReason,
) -> Vec<Vec<String>> {
    vec![
        vec![
            "e".to_string(),
            target_event_id.trim().to_ascii_lowercase(),
            reason.as_str().to_string(),
        ],
        vec![
            "p".to_string(),
            target_author_pubkey.trim().to_ascii_lowercase(),
        ],
    ]
}

/// Parse a `kind 1985` report dismissal matching `cgka_traits::reporting::parse_dismissal`.
pub fn parse_dismissal(tags: &[Vec<String>], _content: &str) -> Option<Vec<String>> {
    let has_namespace = tags.iter().any(|tag| {
        tag.first().is_some_and(|s| s == "L")
            && tag.get(1).is_some_and(|s| s == REPORT_REVIEW_NAMESPACE)
    });
    let has_label = tags.iter().any(|tag| {
        tag.first().is_some_and(|s| s == "l")
            && tag.get(1).is_some_and(|s| s == "dismissed")
            && tag.get(2).is_some_and(|s| s == REPORT_REVIEW_NAMESPACE)
    });
    if !has_namespace || !has_label {
        return None;
    }
    let ids: Vec<String> = tags
        .iter()
        .filter(|tag| tag.first().is_some_and(|s| s == "e"))
        .filter_map(|tag| tag.get(1).filter(|id| event_id_is_valid(id)).cloned())
        .collect();
    (!ids.is_empty()).then_some(ids)
}

/// Build wire tags for a `kind 1985` report dismissal matching `cgka_traits::reporting`.
pub fn build_dismissal_tags(report_event_ids: &[&str]) -> Vec<Vec<String>> {
    let mut tags = vec![
        vec!["L".to_string(), REPORT_REVIEW_NAMESPACE.to_string()],
        vec![
            "l".to_string(),
            "dismissed".to_string(),
            REPORT_REVIEW_NAMESPACE.to_string(),
        ],
    ];
    for id in report_event_ids {
        let norm = id.trim().to_ascii_lowercase();
        if !norm.is_empty() {
            tags.push(vec!["e".to_string(), norm]);
        }
    }
    tags
}

/// Parse a `kind 4891` admin removal matching `cgka_traits::reporting::parse_removal`.
pub fn parse_removal(tags: &[Vec<String>], content: &str) -> Option<String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Decision {
        v: u8,
        action: String,
    }
    let decision: Decision = serde_json::from_str(content).ok()?;
    if decision.v != 1 || decision.action != "remove" {
        return None;
    }
    let mut ids = event_targets(tags)?;
    (ids.len() == 1).then(|| ids.remove(0))
}

/// Build wire tags for a `kind 4891` admin removal matching `cgka_traits::reporting`.
pub fn build_admin_remove_tags(target_event_id: &str) -> Vec<Vec<String>> {
    vec![vec![
        "e".to_string(),
        target_event_id.trim().to_ascii_lowercase(),
    ]]
}

/// Who deleted a message — governs tombstone copy and authority verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeletionSource {
    Author,
    Admin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeletionRecord {
    pub source: DeletionSource,
    pub actor_pubkey_hex: String,
    pub reason: Option<String>,
    pub deleted_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReactionEntry {
    pub event_id: String,
    pub sender_pubkey_hex: String,
    pub emoji: String,
    /// Optional custom emoji shortcode + encrypted `imeta` attachment (`emoji` + `imeta` tags).
    pub custom_shortcode: Option<String>,
    pub custom_imeta: Option<MarmotMediaAttachment>,
    pub created_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditEntry {
    pub event_id: String,
    pub content: String,
    pub created_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportEntry {
    pub report_event_id: String,
    pub target_event_id: String,
    pub reporter_pubkey_hex: String,
    pub category: ReportReason,
    pub reason: String,
    pub created_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PollOption {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedPoll {
    pub question: String,
    pub options: Vec<PollOption>,
    pub multiple_choice: bool,
    pub ends_at: Option<u64>,
}

/// Complete side-indexed view over a single group's decrypted messages.
///
/// Auxiliary kinds (`7`, `1009`, `5`, `4891`, `1018`, `1984`, `1985`) live
/// exclusively in side indices so visible timeline pagination never skips pages
/// or renders reaction/report noise as chat bubbles.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupMessageIndex {
    /// Chronological visible messages (excludes invalidated & auxiliary events).
    pub visible: Vec<DecryptedMarmotMessage>,
    /// Lookup of every message by inner `event_id` (for reply/quote resolution).
    pub by_id: HashMap<String, DecryptedMarmotMessage>,
    /// Reactions keyed by target `event_id`.
    pub reactions: HashMap<String, Vec<ReactionEntry>>,
    /// Chronological edit history keyed by target `event_id` (only author-matching edits).
    pub edits: HashMap<String, Vec<EditEntry>>,
    /// Verified author (`kind 5`) or admin (`kind 4891` + `moderation_grant == Some(true)`) deletions.
    pub deletions: HashMap<String, DeletionRecord>,
    /// Poll votes: `poll_event_id -> (voter_pubkey_hex -> selected option_ids)` (latest wins).
    pub poll_votes: HashMap<String, HashMap<String, Vec<String>>>,
    /// NIP-22 `kind 1111` replies keyed by root `event_id`.
    pub thread_replies: HashMap<String, Vec<DecryptedMarmotMessage>>,
    /// Active (undismissed) `kind 1984` reports keyed by target `event_id`.
    pub active_reports: Vec<ReportEntry>,
}

impl GroupMessageIndex {
    pub fn build(messages: &[DecryptedMarmotMessage], now_secs: u64) -> Self {
        let mut idx = Self::default();
        let mut raw_valid: Vec<&DecryptedMarmotMessage> = Vec::with_capacity(messages.len());

        for m in messages {
            if m.invalidated || m.expires_at.is_some_and(|exp| exp <= now_secs) {
                continue;
            }
            idx.by_id.insert(m.event_id.clone(), m.clone());
            raw_valid.push(m);
        }

        // Track dismissed report IDs from verified admin `kind 1985` labels
        // matching the exact `cgka_traits::reporting::parse_dismissal` schema.
        let mut dismissed_reports: HashSet<String> = HashSet::new();
        for m in &raw_valid {
            if m.kind == KIND_INNER_REVIEW
                && m.moderation_grant == Some(true)
                && let Some(ids) = parse_dismissal(&m.tags, &m.content)
            {
                for rep_id in ids {
                    dismissed_reports.insert(rep_id);
                }
            }
        }

        // Track latest poll vote timestamps per `(poll_id, voter)`.
        let mut vote_timestamps: HashMap<(String, String), u64> = HashMap::new();

        for m in &raw_valid {
            match m.kind {
                KIND_INNER_REACTION => {
                    if let Some(target_id) = first_tag_value(&m.tags, "e") {
                        let emoji = if m.content.trim().is_empty() {
                            "+".to_string()
                        } else {
                            m.content.trim().to_string()
                        };
                        let custom_shortcode = m.tags.iter().find_map(|t| {
                            (t.first().map(String::as_str) == Some("emoji"))
                                .then(|| t.get(1).cloned())
                                .flatten()
                        });
                        let custom_imeta = extract_imeta_attachments(&m.tags).into_iter().next();
                        let list = idx.reactions.entry(target_id).or_default();
                        // Deduplicate identical `(sender, emoji)` reaction pairs.
                        if !list.iter().any(|r| {
                            r.sender_pubkey_hex.eq_ignore_ascii_case(&m.sender_pubkey_hex)
                                && r.emoji == emoji
                        }) {
                            list.push(ReactionEntry {
                                event_id: m.event_id.clone(),
                                sender_pubkey_hex: m.sender_pubkey_hex.clone(),
                                emoji,
                                custom_shortcode,
                                custom_imeta,
                                created_at: m.created_at,
                            });
                        }
                    }
                }
                KIND_INNER_EDIT => {
                    if let Some(target_id) = first_tag_value(&m.tags, "e") {
                        // Only the original author may edit their message.
                        let author_matches = idx.by_id.get(&target_id).is_none_or(|orig| {
                            orig.sender_pubkey_hex
                                .eq_ignore_ascii_case(&m.sender_pubkey_hex)
                        });
                        if author_matches {
                            idx.edits.entry(target_id).or_default().push(EditEntry {
                                event_id: m.event_id.clone(),
                                content: m.content.clone(),
                                created_at: m.created_at,
                            });
                        }
                    }
                }
                KIND_INNER_DELETE => {
                    for target_id in all_tag_values(&m.tags, "e") {
                        // `kind 5` is strictly author-only retraction.
                        let author_matches = idx.by_id.get(&target_id).is_some_and(|orig| {
                            orig.sender_pubkey_hex
                                .eq_ignore_ascii_case(&m.sender_pubkey_hex)
                        });
                        if author_matches {
                            idx.deletions
                                .entry(target_id)
                                .or_insert_with(|| DeletionRecord {
                                    source: DeletionSource::Author,
                                    actor_pubkey_hex: m.sender_pubkey_hex.clone(),
                                    reason: (!m.content.trim().is_empty())
                                        .then(|| m.content.trim().to_string()),
                                    deleted_at: m.created_at,
                                });
                        }
                    }
                }
                KIND_INNER_ADMIN_REMOVE => {
                    // `kind 4891` admin removal verified against source-epoch `moderation_grant == Some(true)`
                    // and strict `cgka_traits::reporting::parse_removal` wire validation.
                    if m.moderation_grant == Some(true)
                        && let Some(target_id) = parse_removal(&m.tags, &m.content)
                    {
                        idx.deletions.insert(
                            target_id,
                            DeletionRecord {
                                source: DeletionSource::Admin,
                                actor_pubkey_hex: m.sender_pubkey_hex.clone(),
                                reason: None,
                                deleted_at: m.created_at,
                            },
                        );
                    }
                }
                KIND_INNER_POLL_RESPONSE => {
                    if let Some(poll_id) = first_tag_value(&m.tags, "e") {
                        let voter = m.sender_pubkey_hex.to_ascii_lowercase();
                        let prev_ts = vote_timestamps
                            .get(&(poll_id.clone(), voter.clone()))
                            .copied()
                            .unwrap_or(0);
                        if m.created_at >= prev_ts {
                            let responses = all_tag_values(&m.tags, "response");
                            if !responses.is_empty() {
                                vote_timestamps.insert((poll_id.clone(), voter.clone()), m.created_at);
                                idx.poll_votes
                                    .entry(poll_id)
                                    .or_default()
                                    .insert(voter, responses);
                            }
                        }
                    }
                }
                KIND_INNER_REPORT => {
                    if !dismissed_reports.contains(&m.event_id.to_ascii_lowercase())
                        && let Some(parsed) = parse_report(&m.tags, &m.content)
                    {
                        let note = m.content.trim();
                        let reason = if note.is_empty() {
                            parsed.reason.label().to_string()
                        } else {
                            format!("{} — {note}", parsed.reason.label())
                        };
                        idx.active_reports.push(ReportEntry {
                            report_event_id: m.event_id.clone(),
                            target_event_id: parsed.target.to_string(),
                            reporter_pubkey_hex: m.sender_pubkey_hex.clone(),
                            category: parsed.reason,
                            reason,
                            created_at: m.created_at,
                        });
                    }
                }
                KIND_INNER_REVIEW => {
                    // Moderation labels never render as timeline chat bubbles.
                }
                KIND_INNER_THREAD_REPLY => {
                    // Track both in the root thread drawer AND visible timeline.
                    if let Some(root_id) = resolve_thread_root_id(m, &idx.by_id) {
                        idx.thread_replies
                            .entry(root_id)
                            .or_default()
                            .push((*m).clone());
                    }
                    idx.visible.push((*m).clone());
                }
                _ => {
                    // `9`, `1068`, `1210`, calendar events, and unknown kinds render cleanly.
                    idx.visible.push((*m).clone());
                }
            }
        }

        for list in idx.edits.values_mut() {
            list.sort_compact_by_key(|e| e.created_at);
        }
        for list in idx.thread_replies.values_mut() {
            list.sort_compact_by_key(|m| (m.created_at, m.event_id.clone()));
        }
        idx.visible
            .sort_compact_by_key(|m| (m.created_at, m.event_id.clone()));
        idx
    }

    /// Effective text of a message (taking latest author edit or returning `None` if deleted).
    pub fn effective_content<'a>(&'a self, msg: &'a DecryptedMarmotMessage) -> Option<&'a str> {
        if self.deletions.contains_key(&msg.event_id) {
            return None;
        }
        if let Some(edit) = self.edits.get(&msg.event_id).and_then(|v| v.last()) {
            Some(edit.content.as_str())
        } else {
            Some(msg.content.as_str())
        }
    }

    /// Safe quote preview for a replied-to or quoted message ID — ALWAYS scrubs
    /// deleted text so tombstoned content never leaks via quotes.
    pub fn safe_quote_preview(&self, target_id: &str) -> (Option<String>, String) {
        if let Some(del) = self.deletions.get(target_id) {
            let label = match del.source {
                DeletionSource::Author => "Message deleted by author",
                DeletionSource::Admin => "Message removed by admin",
            };
            return (None, label.to_string());
        }
        if let Some(orig) = self.by_id.get(target_id) {
            let text = self.effective_content(orig).unwrap_or("");
            let preview = if !text.trim().is_empty() {
                sanitize_chat_preview(text, 90)
            } else if !extract_imeta_attachments(&orig.tags).is_empty() {
                "Encrypted attachment".to_string()
            } else {
                "Encrypted message".to_string()
            };
            (Some(orig.sender_pubkey_hex.clone()), preview)
        } else {
            (None, "Referenced message unavailable".to_string())
        }
    }
}

/// Resolve NIP-22 `kind 1111` root event ID, supporting both canonical `["E", root_id, ...]`
/// and legacy `e`-only replies by walking stored parent pointers (bounded depth).
pub fn resolve_thread_root_id(
    msg: &DecryptedMarmotMessage,
    by_id: &HashMap<String, DecryptedMarmotMessage>,
) -> Option<String> {
    if let Some(upper_e) = first_tag_value(&msg.tags, "E") {
        return Some(upper_e);
    }
    let mut cur = first_tag_value(&msg.tags, "e")?;
    let mut visited = HashSet::new();
    for _ in 0..16 {
        if !visited.insert(cur.clone()) {
            break;
        }
        let Some(parent) = by_id.get(&cur) else {
            break;
        };
        if parent.kind != KIND_INNER_THREAD_REPLY {
            break;
        }
        if let Some(upper_e) = first_tag_value(&parent.tags, "E") {
            return Some(upper_e);
        }
        if let Some(next_parent) = first_tag_value(&parent.tags, "e") {
            cur = next_parent;
        } else {
            break;
        }
    }
    Some(cur)
}

/// Extract reply-to event ID (`e` tag) from a chat or thread message.
pub fn reply_to_event_id(msg: &DecryptedMarmotMessage) -> Option<String> {
    first_tag_value(&msg.tags, "e")
}

/// Extract quoted event ID (`q` tag) from a chat message.
pub fn quote_event_id(msg: &DecryptedMarmotMessage) -> Option<String> {
    first_tag_value(&msg.tags, "q")
}

/// Extract all valid `imeta` encrypted attachments from a message's tags.
pub fn extract_imeta_attachments(tags: &[Vec<String>]) -> Vec<MarmotMediaAttachment> {
    tags.iter()
        .filter(|t| t.first().map(String::as_str) == Some("imeta"))
        .filter_map(|t| parse_imeta_tag(t))
        .collect()
}

/// Parse a NIP-88 (`kind 1068`) encrypted poll event.
pub fn parse_poll(msg: &DecryptedMarmotMessage) -> ParsedPoll {
    let mut options = Vec::new();
    let mut multiple_choice = false;
    let mut ends_at = None;
    for t in &msg.tags {
        match t.first().map(String::as_str) {
            Some("option") => {
                if let (Some(id), Some(label)) = (t.get(1), t.get(2))
                    && !id.trim().is_empty()
                    && !label.trim().is_empty()
                {
                    options.push(PollOption {
                        id: id.clone(),
                        label: label.clone(),
                    });
                }
            }
            Some("polltype") => {
                if t.get(1)
                    .is_some_and(|v| v.eq_ignore_ascii_case("multiplechoice"))
                {
                    multiple_choice = true;
                }
            }
            Some("endsAt") | Some("endsat") => {
                ends_at = t.get(1).and_then(|v| v.parse::<u64>().ok());
            }
            _ => {}
        }
    }
    ParsedPoll {
        question: msg.content.clone(),
        options,
        multiple_choice,
        ends_at,
    }
}

/// Build tags for a NIP-22 `kind 1111` thread reply inside a Marmot group.
///
/// Per MDK wire spec, deliberately OMITS lowercase `p` for the parent author
/// because lowercase `p` is reserved exclusively for NIP-27 @-mentions.
pub fn build_nip22_thread_reply_tags(
    root: &DecryptedMarmotMessage,
    parent: &DecryptedMarmotMessage,
    mentioned_pubkeys: &[String],
) -> Vec<Vec<String>> {
    let mut tags = vec![
        vec![
            "E".to_string(),
            root.event_id.clone(),
            String::new(),
            root.sender_pubkey_hex.clone(),
        ],
        vec!["K".to_string(), root.kind.to_string()],
        vec!["P".to_string(), root.sender_pubkey_hex.clone()],
        vec![
            "e".to_string(),
            parent.event_id.clone(),
            String::new(),
            parent.sender_pubkey_hex.clone(),
        ],
        vec!["k".to_string(), parent.kind.to_string()],
    ];
    for pk in mentioned_pubkeys {
        if !pk.is_empty() {
            tags.push(vec!["p".to_string(), pk.clone()]);
        }
    }
    tags
}

/// Format all 10 MDK `kind 1210` synthesized group system events into concise
/// human-readable status rows.
pub fn format_system_row(msg: &DecryptedMarmotMessage) -> String {
    if !msg.content.trim().is_empty() {
        return msg.content.clone();
    }
    let sys_type = first_tag_value(&msg.tags, "type")
        .or_else(|| first_tag_value(&msg.tags, "system_type"))
        .unwrap_or_default();
    match sys_type.as_str() {
        "member_added" => "A member was added to the group".to_string(),
        "member_removed" => "A member was removed from the group".to_string(),
        "member_left" => "A member left the group".to_string(),
        "admin_added" => "Admin role was granted".to_string(),
        "admin_removed" => "Admin role was revoked".to_string(),
        "group_renamed" => "Group details were updated".to_string(),
        "group_avatar_changed" => "Group avatar was updated".to_string(),
        "disappearing_timer_changed" => "Disappearing message timer was updated".to_string(),
        "group_disbanded" => "This group was disbanded by an admin".to_string(),
        "group_reinitialized" => "Group upgraded to a new MLS epoch/ciphersuite".to_string(),
        _ => "Group state updated".to_string(),
    }
}

/// Resolve display identity for a Marmot group: unnamed 2-member groups display
/// the peer's display name (1:1 presentation); named groups show the group name.
pub fn resolve_group_display_title(group: &MarmotGroupSummary, our_pubkey_hex: &str) -> String {
    if !group.name.trim().is_empty() {
        return group.name.clone();
    }
    let others: Vec<&String> = group
        .members
        .iter()
        .filter(|pk| our_pubkey_hex.is_empty() || !pk.eq_ignore_ascii_case(our_pubkey_hex))
        .collect();
    if others.len() == 1 {
        let peer = others[0];
        return nostrblue_core::stores::profiles::get_cached_profile_tracked(peer)
            .map(|p| p.get_display_name())
            .unwrap_or_else(|| nostrblue_protocol::format::truncate_pubkey(peer));
    }
    if !others.is_empty() {
        return others
            .iter()
            .take(3)
            .map(|pk| {
                nostrblue_core::stores::profiles::get_cached_profile_tracked(pk)
                    .map(|p| p.get_display_name())
                    .unwrap_or_else(|| nostrblue_protocol::format::truncate_pubkey(pk))
            })
            .collect::<Vec<_>>()
            .join(", ");
    }
    "Encrypted Group".to_string()
}

/// Format disappearing-message retention duration (seconds) into a compact pill label.
pub fn format_retention_label(secs: u64) -> &'static str {
    match secs {
        0 => "Off",
        1..=3_600 => "1h",
        3_601..=86_400 => "24h",
        86_401..=604_800 => "7d",
        604_801..=2_592_000 => "30d",
        _ => "90d",
    }
}

/// Validate a `0x8007` group avatar URL against SSRF / non-HTTPS targets before rendering.
///
/// Delegates to the canonical [`nostrblue_core::utils::validation::is_public_media_url`]
/// validator (HTTPS-only, no embedded credentials, rejects loopback, private,
/// link-local, CGNAT, IPv4-mapped IPv6, NAT64, 6to4, Teredo, and local hostnames)
/// and additionally rejects fragment-bearing URLs.
pub fn is_safe_group_avatar_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('#') {
        return false;
    }
    nostrblue_core::utils::validation::is_public_media_url(trimmed)
}

/// Format a message JSON snapshot for the "View event data" inspector, masking
/// raw tags on tombstoned messages so deleted metadata never leaks.
pub fn format_event_inspector_json(
    msg: &DecryptedMarmotMessage,
    is_deleted: bool,
) -> String {
    if is_deleted {
        serde_json::to_string_pretty(&serde_json::json!({
            "event_id": msg.event_id,
            "outer_event_id": msg.outer_event_id,
            "mls_group_id_hex": msg.mls_group_id_hex,
            "sender_pubkey_hex": msg.sender_pubkey_hex,
            "kind": msg.kind,
            "created_at": msg.created_at,
            "epoch": msg.epoch,
            "deleted": true,
            "content": "[redacted]",
            "tags": [],
        }))
        .unwrap_or_else(|_| "{}".to_string())
    } else {
        serde_json::to_string_pretty(msg).unwrap_or_else(|_| "{}".to_string())
    }
}

/// Check if an inner kind is a known Marmot kind rendered with specialized UI.
pub fn is_known_inner_kind(kind: u16) -> bool {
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

pub fn first_tag_value(tags: &[Vec<String>], key: &str) -> Option<String> {
    tags.iter()
        .find(|t| t.first().map(String::as_str) == Some(key))
        .and_then(|t| t.get(1))
        .cloned()
        .filter(|s| !s.is_empty())
}

pub fn all_tag_values(tags: &[Vec<String>], key: &str) -> Vec<String> {
    tags.iter()
        .filter(|t| t.first().map(String::as_str) == Some(key))
        .filter_map(|t| t.get(1).cloned())
        .filter(|s| !s.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: &str, kind: u16, sender: &str, content: &str, tags: Vec<Vec<String>>, ts: u64) -> DecryptedMarmotMessage {
        DecryptedMarmotMessage {
            event_id: id.to_string(),
            outer_event_id: format!("outer-{id}"),
            mls_group_id_hex: "g1".to_string(),
            nostr_group_id_hex: "h1".to_string(),
            sender_pubkey_hex: sender.to_string(),
            kind,
            tags,
            content: content.to_string(),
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
    fn nip22_thread_tags_omit_parent_lowercase_p() {
        let root = msg("r1", 9, "alice", "Root post", vec![], 10);
        let parent = msg("p1", 1111, "bob", "First reply", vec![], 20);
        let tags = build_nip22_thread_reply_tags(&root, &parent, &["carol".to_string()]);
        // Must have uppercase P for root author, lowercase p ONLY for explicit mention carol.
        assert!(tags.iter().any(|t| t == &vec!["P", "alice"]));
        assert!(tags.iter().any(|t| t == &vec!["p", "carol"]));
        assert!(!tags.iter().any(|t| t == &vec!["p", "bob"]));
    }

    #[test]
    fn admin_delete_requires_moderation_grant_and_scrubs_quotes() {
        let orig_id = "11".repeat(32);
        let del_bad_id = "22".repeat(32);
        let del_malformed_id = "33".repeat(32);
        let del_ok_id = "44".repeat(32);
        let orig = msg(&orig_id, 9, &"aa".repeat(32), "secret text", vec![], 10);

        let mut fake_admin_del = msg(
            &del_bad_id,
            KIND_INNER_ADMIN_REMOVE,
            &"bb".repeat(32),
            ADMIN_REMOVE_CONTENT_V1,
            build_admin_remove_tags(&orig_id),
            20,
        );
        fake_admin_del.moderation_grant = Some(false);
        let idx_unauth = GroupMessageIndex::build(&[orig.clone(), fake_admin_del], 100);
        assert!(!idx_unauth.deletions.contains_key(&orig_id));
        assert_eq!(idx_unauth.safe_quote_preview(&orig_id).1, "secret text");

        // Legacy non-JSON content must be rejected even with `moderation_grant == Some(true)`.
        let mut legacy_admin_del = msg(
            &del_malformed_id,
            KIND_INNER_ADMIN_REMOVE,
            &"cc".repeat(32),
            "Removed by admin",
            build_admin_remove_tags(&orig_id),
            22,
        );
        legacy_admin_del.moderation_grant = Some(true);
        let idx_legacy = GroupMessageIndex::build(&[orig.clone(), legacy_admin_del], 100);
        assert!(!idx_legacy.deletions.contains_key(&orig_id));

        let mut real_admin_del = msg(
            &del_ok_id,
            KIND_INNER_ADMIN_REMOVE,
            &"cc".repeat(32),
            ADMIN_REMOVE_CONTENT_V1,
            build_admin_remove_tags(&orig_id),
            25,
        );
        real_admin_del.moderation_grant = Some(true);
        let idx_auth = GroupMessageIndex::build(&[orig, real_admin_del], 100);
        assert_eq!(
            idx_auth.deletions.get(&orig_id).map(|d| d.source),
            Some(DeletionSource::Admin)
        );
        assert_eq!(
            idx_auth.safe_quote_preview(&orig_id).1,
            "Message removed by admin"
        );
        assert_eq!(idx_auth.visible.len(), 1);
    }

    #[test]
    fn kind_4891_removal_wire_round_trip_and_strict_validation() {
        let target_id = "ab".repeat(32);
        let tags = build_admin_remove_tags(&target_id);
        assert_eq!(
            parse_removal(&tags, ADMIN_REMOVE_CONTENT_V1),
            Some(target_id.clone())
        );

        // Extension entries on `e` tag and unrelated tags remain tolerated per `cgka_traits`.
        let ext_tags = vec![
            vec!["e".into(), target_id.clone(), "extension".into()],
            vec!["other".into(), "ignored".into()],
        ];
        assert_eq!(
            parse_removal(&ext_tags, ADMIN_REMOVE_CONTENT_V1),
            Some(target_id.clone())
        );

        for bad_content in [
            "Removed by admin",
            r#"{"v":1,"v":1,"action":"remove"}"#,
            r#"{"v":1.0,"action":"remove"}"#,
            r#"{"v":1,"action":"remove","extra":0}"#,
            r#"{"v":2,"action":"remove"}"#,
            r#"{"v":1,"action":"dismiss"}"#,
        ] {
            assert!(
                parse_removal(&tags, bad_content).is_none(),
                "content must be rejected: {bad_content}"
            );
        }

        // Duplicate `e` tags or invalid/uppercase IDs must be rejected.
        let dup_tags = vec![
            vec!["e".into(), target_id.clone()],
            vec!["e".into(), target_id.clone()],
        ];
        assert!(parse_removal(&dup_tags, ADMIN_REMOVE_CONTENT_V1).is_none());
        let upper_tags = vec![vec!["e".into(), target_id.to_uppercase()]];
        assert!(parse_removal(&upper_tags, ADMIN_REMOVE_CONTENT_V1).is_none());
        assert!(parse_removal(&[vec!["e".into(), "short".into()]], ADMIN_REMOVE_CONTENT_V1).is_none());
    }

    #[test]
    fn kind_1984_report_and_1985_dismissal_wire_round_trip() {
        let target_id = "11".repeat(32);
        let author_pk = "22".repeat(32);
        let reporter_pk = "33".repeat(32);
        let admin_pk = "44".repeat(32);
        let orig = msg(&target_id, 9, &author_pk, "Reported message", vec![], 10);

        for (i, &reason) in ReportReason::ALL.iter().enumerate() {
            let report_id = format!("{:064x}", i + 1);
            let rep_tags = build_report_tags(&target_id, &author_pk, reason);
            let parsed = parse_report(&rep_tags, "extra note").expect("valid NIP-56 report");
            assert_eq!(parsed.target, target_id);
            assert_eq!(parsed.author, author_pk);
            assert_eq!(parsed.reason, reason);

            let report_msg = msg(
                &report_id,
                KIND_INNER_REPORT,
                &reporter_pk,
                "extra note",
                rep_tags,
                20,
            );

            // Legacy wrong namespace must NOT dismiss the report.
            let mut wrong_ns_dismiss = msg(
                &"55".repeat(32),
                KIND_INNER_REVIEW,
                &admin_pk,
                "",
                vec![
                    vec!["L".into(), "marmot.moderation".into()],
                    vec!["l".into(), "dismissed".into(), "marmot.moderation".into()],
                    vec!["e".into(), report_id.clone()],
                ],
                25,
            );
            wrong_ns_dismiss.moderation_grant = Some(true);
            assert!(parse_dismissal(&wrong_ns_dismiss.tags, "").is_none());
            let idx_open = GroupMessageIndex::build(
                &[orig.clone(), report_msg.clone(), wrong_ns_dismiss],
                100,
            );
            assert_eq!(idx_open.active_reports.len(), 1);
            assert_eq!(idx_open.active_reports[0].category, reason);

            // Spec-compliant dismissal without `moderation_grant == Some(true)` must NOT dismiss.
            let dismiss_tags = build_dismissal_tags(&[&report_id]);
            assert_eq!(parse_dismissal(&dismiss_tags, ""), Some(vec![report_id.clone()]));
            let mut unauth_dismiss = msg(
                &"66".repeat(32),
                KIND_INNER_REVIEW,
                &reporter_pk,
                "",
                dismiss_tags.clone(),
                30,
            );
            unauth_dismiss.moderation_grant = Some(false);
            let idx_still_open = GroupMessageIndex::build(
                &[orig.clone(), report_msg.clone(), unauth_dismiss],
                100,
            );
            assert_eq!(idx_still_open.active_reports.len(), 1);

            // Authorized spec-compliant dismissal clears the report.
            let mut auth_dismiss = msg(
                &"77".repeat(32),
                KIND_INNER_REVIEW,
                &admin_pk,
                "",
                dismiss_tags,
                35,
            );
            auth_dismiss.moderation_grant = Some(true);
            let idx_dismissed =
                GroupMessageIndex::build(&[orig.clone(), report_msg, auth_dismiss], 100);
            assert!(idx_dismissed.active_reports.is_empty());
        }
    }

    #[test]
    fn safe_avatar_url_rejects_ssrf_and_http() {
        assert!(is_safe_group_avatar_url(
            "https://cdn.example.com/avatar.webp"
        ));
        assert!(is_safe_group_avatar_url(
            "https://cdn.example.com:8443/avatar.webp"
        ));
        for rejected in [
            "http://cdn.example.com/avatar.webp",
            "javascript:alert(1)",
            "data:image/png;base64,AA==",
            "https://127.0.0.1/avatar.png",
            "https://127.0.0.2/avatar.png",
            "https://localhost/avatar.png",
            "https://localhost./avatar.png",
            "https://db.localhost/avatar.png",
            "https://printer.local/avatar.png",
            "https://svc.internal/avatar.png",
            "https://10.0.0.1/avatar.png",
            "https://172.16.0.1/avatar.png",
            "https://192.168.1.1/avatar.png",
            "https://169.254.169.254/latest/meta-data",
            "https://100.64.0.1/avatar.png",
            "https://0.0.0.0/avatar.png",
            "https://[::1]/avatar.png",
            "https://[fe80::1]/avatar.png",
            "https://[fc00::1]/avatar.png",
            "https://[::ffff:127.0.0.1]/avatar.png",
            "https://[::ffff:10.0.0.1]/avatar.png",
            "https://[64:ff9b::127.0.0.1]/avatar.png",
            "https://[2002:7f00:0001::1]/avatar.png",
            "https://[2001:0::1]/avatar.png",
            "https://user:pass@cdn.example.com/a.png",
            "https://cdn.example.com/a.png#frag",
        ] {
            assert!(
                !is_safe_group_avatar_url(rejected),
                "{rejected} must be rejected"
            );
        }
    }
}
