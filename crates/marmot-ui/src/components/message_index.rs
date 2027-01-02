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

/// Tag name carrying a positive integer vote revision on `kind 1018` poll responses
/// (matches `cgka_traits::polls::POLL_REVISION_TAG`).
pub const POLL_REVISION_TAG: &str = "marmot-poll-revision";
const POLL_MIN_OPTIONS: usize = 2;
const POLL_MAX_OPTIONS: usize = 10;
const POLL_MAX_OPTION_ID_BYTES: usize = 64;
const POLL_MAX_TAGS: usize = 32;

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
    /// Latest winning `marmot-poll-revision` per `(poll_event_id, voter_pubkey_hex)`.
    pub poll_vote_revisions: HashMap<(String, String), i64>,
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
            if m.is_content_scrubbed()
                || m.invalidated
                || m.expires_at.is_some_and(|exp| exp <= now_secs)
            {
                continue;
            }
            let id_lower = m.event_id.to_ascii_lowercase();
            idx.by_id.insert(id_lower, m.clone());
            raw_valid.push(m);
        }

        // Track retracted reaction event IDs from author-verified `kind 5` deletions
        // before indexing `kind 7` reactions so toggled-off reactions vanish cleanly.
        let mut retracted_reaction_ids: HashSet<String> = HashSet::new();
        for m in &raw_valid {
            if m.kind == KIND_INNER_DELETE {
                for target_raw in all_tag_values(&m.tags, "e") {
                    let target_id = target_raw.to_ascii_lowercase();
                    if let Some(orig) = idx.by_id.get(&target_id)
                        && orig.kind == KIND_INNER_REACTION
                        && orig
                            .sender_pubkey_hex
                            .eq_ignore_ascii_case(&m.sender_pubkey_hex)
                    {
                        retracted_reaction_ids.insert(target_id);
                    }
                }
            }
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

        // Pre-parse all valid `kind 1068` polls so `kind 1018` responses can be
        // validated regardless of delivery order within the slice.
        let mut parsed_polls: HashMap<String, (u64, ParsedPoll, HashSet<String>)> = HashMap::new();
        for m in &raw_valid {
            if m.kind == KIND_INNER_POLL {
                let poll = parse_poll(m);
                if poll.options.len() >= POLL_MIN_OPTIONS {
                    let valid_ids: HashSet<String> =
                        poll.options.iter().map(|o| o.id.clone()).collect();
                    parsed_polls.insert(
                        m.event_id.to_ascii_lowercase(),
                        (m.created_at, poll, valid_ids),
                    );
                }
            }
        }

        // Track winning vote ordering key `(created_at, revision, event_id)` per
        // `(poll_id, voter_pubkey_hex)` (mirrors `cgka_traits::polls` revision rules).
        let mut vote_watermarks: HashMap<(String, String), (u64, i64, String)> = HashMap::new();

        for m in &raw_valid {
            match m.kind {
                KIND_INNER_REACTION => {
                    if retracted_reaction_ids.contains(&m.event_id.to_ascii_lowercase()) {
                        continue;
                    }
                    if let Some(target_raw) = first_tag_value(&m.tags, "e") {
                        let target_id = target_raw.to_ascii_lowercase();
                        let emoji = if m.content.trim().is_empty() {
                            "+".to_string()
                        } else {
                            m.content.trim().to_string()
                        };
                        let emoji_tag = m.tags.iter().find(|t| {
                            t.first().map(String::as_str) == Some("emoji")
                        });
                        let custom_shortcode = emoji_tag.and_then(|t| t.get(1).cloned());
                        let emoji_locator = emoji_tag
                            .and_then(|t| t.get(2))
                            .map(|s| s.trim())
                            .filter(|s| !s.is_empty());
                        let imetas = extract_imeta_attachments(&m.tags);
                        // Canonical MIP-04 InlineEmoji matches `emoji[2]` to the
                        // `imeta` locator URL; fall back to first `imeta` for legacy emitters.
                        let custom_imeta = emoji_locator
                            .and_then(|loc| {
                                imetas
                                    .iter()
                                    .find(|att| {
                                        att.blossom_urls()
                                            .iter()
                                            .any(|u| u.trim().eq_ignore_ascii_case(loc))
                                    })
                                    .cloned()
                            })
                            .or_else(|| imetas.into_iter().next());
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
                    if let Some(target_raw) = first_tag_value(&m.tags, "e") {
                        let target_id = target_raw.to_ascii_lowercase();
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
                    for target_raw in all_tag_values(&m.tags, "e") {
                        let target_id = target_raw.to_ascii_lowercase();
                        // `kind 5` is strictly author-only retraction.
                        let author_matches = idx.by_id.get(&target_id).is_some_and(|orig| {
                            orig.kind != KIND_INNER_REACTION
                                && orig
                                    .sender_pubkey_hex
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
                        && let Some(target_raw) = parse_removal(&m.tags, &m.content)
                    {
                        idx.deletions.insert(
                            target_raw.to_ascii_lowercase(),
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
                    if let Some(mut parsed_resp) = parse_poll_response(m) {
                        parsed_resp.poll_id = parsed_resp.poll_id.to_ascii_lowercase();
                        if let Some((poll_created_at, poll, valid_option_ids)) =
                            parsed_polls.get(&parsed_resp.poll_id)
                        {
                            // Reject votes predating poll creation or arriving after deadline.
                            if m.created_at < *poll_created_at
                                || poll.ends_at.is_some_and(|deadline| m.created_at > deadline)
                            {
                                continue;
                            }
                            // Non-withdrawal responses must select valid poll options and obey
                            // single-choice vs multi-choice limits.
                            if !parsed_resp.responses.is_empty() {
                                if !poll.multiple_choice && parsed_resp.responses.len() != 1 {
                                    continue;
                                }
                                if !parsed_resp
                                    .responses
                                    .iter()
                                    .all(|opt| valid_option_ids.contains(opt))
                                {
                                    continue;
                                }
                            }

                            let voter = m.sender_pubkey_hex.to_ascii_lowercase();
                            let key = (parsed_resp.poll_id.clone(), voter.clone());
                            let candidate = (m.created_at, parsed_resp.revision, m.event_id.clone());
                            let is_newer = vote_watermarks
                                .get(&key)
                                .is_none_or(|prev| candidate > *prev);
                            if is_newer {
                                vote_watermarks.insert(key.clone(), candidate);
                                idx.poll_vote_revisions.insert(key, parsed_resp.revision);
                                if parsed_resp.responses.is_empty() {
                                    // Stamped withdrawal: clear active selection while keeping
                                    // `vote_watermarks` so older votes cannot resurrect it.
                                    if let Some(voters) =
                                        idx.poll_votes.get_mut(&parsed_resp.poll_id)
                                    {
                                        voters.remove(&voter);
                                    }
                                } else {
                                    idx.poll_votes
                                        .entry(parsed_resp.poll_id)
                                        .or_default()
                                        .insert(voter, parsed_resp.responses);
                                }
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
                            .entry(root_id.to_ascii_lowercase())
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
            list.sort_compact_by_key(|e| (e.created_at, e.event_id.to_ascii_lowercase()));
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
        let key = msg.event_id.to_ascii_lowercase();
        if self.deletions.contains_key(&key) {
            return None;
        }
        if let Some(edit) = self.edits.get(&key).and_then(|v| v.last()) {
            Some(edit.content.as_str())
        } else {
            Some(msg.content.as_str())
        }
    }

    /// Latest winning `marmot-poll-revision` recorded for `(poll_id, voter_hex)` (0 if none).
    pub fn latest_poll_vote_revision(&self, poll_id: &str, voter_hex: &str) -> i64 {
        self.poll_vote_revisions
            .get(&(
                poll_id.to_ascii_lowercase(),
                voter_hex.to_ascii_lowercase(),
            ))
            .copied()
            .unwrap_or(0)
    }

    /// Safe quote preview for a replied-to or quoted message ID — ALWAYS scrubs
    /// deleted text so tombstoned content never leaks via quotes.
    pub fn safe_quote_preview(&self, target_id: &str) -> (Option<String>, String) {
        let key = target_id.to_ascii_lowercase();
        if let Some(del) = self.deletions.get(&key) {
            let label = match del.source {
                DeletionSource::Author => "Message deleted by author",
                DeletionSource::Admin => "Message removed by admin",
            };
            return (None, label.to_string());
        }
        if let Some(orig) = self.by_id.get(&key) {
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
        return Some(upper_e.to_ascii_lowercase());
    }
    let mut cur = first_tag_value(&msg.tags, "e")?.to_ascii_lowercase();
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
            return Some(upper_e.to_ascii_lowercase());
        }
        if let Some(next_parent) = first_tag_value(&parent.tags, "e") {
            cur = next_parent.to_ascii_lowercase();
        } else {
            break;
        }
    }
    Some(cur)
}

/// Extract reply-to event ID (`e` or `q` tag) from a chat or thread message.
pub fn reply_to_event_id(msg: &DecryptedMarmotMessage) -> Option<String> {
    first_tag_value(&msg.tags, "e").or_else(|| first_tag_value(&msg.tags, "q"))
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

fn is_valid_poll_option_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= POLL_MAX_OPTION_ID_BYTES
        && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn parse_poll_revision_tag(tags: &[Vec<String>]) -> Option<i64> {
    let mut found: Option<i64> = None;
    for tag in tags {
        if tag.first().map(String::as_str) != Some(POLL_REVISION_TAG) {
            continue;
        }
        if found.is_some() {
            // Duplicate revision tags are malformed.
            return None;
        }
        let raw = tag.get(1)?.as_str();
        if raw.is_empty()
            || !raw.as_bytes()[0].is_ascii_digit()
            || raw.as_bytes()[0] == b'0'
            || !raw.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let rev = raw.parse::<i64>().ok()?;
        if rev <= 0 {
            return None;
        }
        found = Some(rev);
    }
    Some(found.unwrap_or(0))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedPollResponse {
    poll_id: String,
    revision: i64,
    responses: Vec<String>,
}

/// Strictly validate a `kind 1018` poll response matching `cgka_traits::polls`:
/// - empty content and `<= 32` tags
/// - single 64-hex lowercase `e` tag
/// - optional positive `marmot-poll-revision` integer tag
/// - unique ASCII-alphanumeric `response` option IDs
/// - empty selection allowed ONLY when stamped with `revision > 0` (withdrawal).
fn parse_poll_response(msg: &DecryptedMarmotMessage) -> Option<ParsedPollResponse> {
    if !msg.content.is_empty() || msg.tags.len() > POLL_MAX_TAGS {
        return None;
    }
    let e_tag = one_tag(&msg.tags, "e")?;
    let poll_id = e_tag.get(1)?.as_str();
    if !event_id_is_valid(poll_id) {
        return None;
    }
    let revision = parse_poll_revision_tag(&msg.tags)?;
    let mut seen: HashSet<&str> = HashSet::new();
    let mut responses: Vec<String> = Vec::new();
    for tag in &msg.tags {
        if tag.first().map(String::as_str) != Some("response") {
            continue;
        }
        let opt_id = tag.get(1)?.as_str();
        if !is_valid_poll_option_id(opt_id) || !seen.insert(opt_id) {
            return None;
        }
        responses.push(opt_id.to_string());
    }
    // Unstamped empty response is rejected; stamped empty response is a valid withdrawal.
    if responses.is_empty() && revision == 0 {
        return None;
    }
    Some(ParsedPollResponse {
        poll_id: poll_id.to_string(),
        revision,
        responses,
    })
}

/// Parse a NIP-88 (`kind 1068`) encrypted poll event.
pub fn parse_poll(msg: &DecryptedMarmotMessage) -> ParsedPoll {
    let mut options = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut multiple_choice = false;
    let mut ends_at = None;
    for t in &msg.tags {
        match t.first().map(String::as_str) {
            Some("option") => {
                if let (Some(id), Some(label)) = (t.get(1), t.get(2))
                    && is_valid_poll_option_id(id)
                    && !label.trim().is_empty()
                    && options.len() < POLL_MAX_OPTIONS
                    && seen_ids.insert(id.clone())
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

/// Format disappearing-message retention duration (seconds) into an exact compact pill label.
pub fn format_retention_label(secs: u64) -> String {
    if secs == 0 {
        return "Off".to_string();
    }
    if secs < 60 {
        return format!("{secs}s");
    }
    if secs < 3_600 {
        return format!("{}m", secs / 60);
    }
    if secs < 86_400 {
        return format!("{}h", secs / 3_600);
    }
    if secs == 86_400 {
        return "24h".to_string();
    }
    if secs >= 365 * 86_400 {
        return format!("{}y", secs / (365 * 86_400));
    }
    format!("{}d", secs / 86_400)
}

/// Format a Unix timestamp (seconds) into a compact local wall-clock time (`HH:MM`)
/// for chat message bubbles and modals, using `nostrblue_platform::timezone`.
pub fn format_message_time(ts_secs: u64) -> String {
    let tz = nostrblue_platform::timezone::local_iana_timezone().unwrap_or("UTC");
    let Some(parts) = nostrblue_platform::timezone::zoned_parts_from_utc(ts_secs as i64, tz)
        .or_else(|| nostrblue_platform::timezone::zoned_parts_from_utc(ts_secs as i64, "UTC"))
    else {
        return String::new();
    };
    format!("{:02}:{:02}", parts.hour, parts.minute)
}

/// Format a Unix timestamp (seconds) into a human-readable date + time for edit history modals.
pub fn format_message_datetime(ts_secs: u64) -> String {
    let tz = nostrblue_platform::timezone::local_iana_timezone().unwrap_or("UTC");
    let Some(parts) = nostrblue_platform::timezone::zoned_parts_from_utc(ts_secs as i64, tz)
        .or_else(|| nostrblue_platform::timezone::zoned_parts_from_utc(ts_secs as i64, "UTC"))
    else {
        return format!("{ts_secs}");
    };
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mon = MONTHS
        .get((parts.month as usize).saturating_sub(1))
        .copied()
        .unwrap_or("Jan");
    format!(
        "{mon} {}, {} {:02}:{:02}",
        parts.day, parts.year, parts.hour, parts.minute
    )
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

/// Fail-closed UI privacy wall predicate for remote media/avatar fetches inside
/// Marmot groups. Returns `true` whenever remote HTTP fetches MUST be withheld:
/// - Group is pending invitation confirmation, removed, or disbanded
/// - Signed-in user's mute/block list has not finished hydrating yet (`None`)
/// - Message sender is blocked
/// - 1:1 DM sole peer is blocked
pub fn withholds_remote_fetches(
    group: &MarmotGroupSummary,
    our_pubkey_hex: &str,
    sender_pubkey_hex: Option<&str>,
    blocked_users: Option<&std::collections::HashSet<String>>,
    is_authenticated: bool,
) -> bool {
    if group.pending_confirmation
        || group.is_removed
        || group.lifecycle == nostrblue_protocol::marmot_types::GroupLifecycle::Disbanded
    {
        return true;
    }
    if is_authenticated && blocked_users.is_none() {
        return true;
    }
    if let Some(blocked) = blocked_users {
        let is_blocked = |pk: &str| {
            let lower = pk.to_ascii_lowercase();
            blocked.contains(pk) || blocked.contains(&lower)
        };
        if let Some(sender) = sender_pubkey_hex
            && !sender.is_empty()
            && is_blocked(sender)
        {
            return true;
        }
        let others: Vec<&str> = group
            .members
            .iter()
            .map(String::as_str)
            .filter(|pk| our_pubkey_hex.is_empty() || !pk.eq_ignore_ascii_case(our_pubkey_hex))
            .collect();
        if others.len() == 1 && is_blocked(others[0]) {
            return true;
        }
    }
    false
}

/// Fail-closed per-peer UI privacy wall predicate for reaction lists and thread
/// drawers where group-level `group_withhold_remote` is already known (`P2-40`).
/// Returns `true` whenever remote HTTP fetches for `peer_pubkey_hex` MUST be
/// withheld:
/// - Group-level privacy wall is already active (`group_withhold_remote`)
/// - Signed-in user's mute/block list has not finished hydrating yet (`None`)
/// - `peer_pubkey_hex` is in `blocked_users`
pub fn withholds_peer_remote_fetches(
    group_withhold_remote: bool,
    peer_pubkey_hex: &str,
    blocked_users: Option<&std::collections::HashSet<String>>,
    is_authenticated: bool,
) -> bool {
    if group_withhold_remote {
        return true;
    }
    if is_authenticated && blocked_users.is_none() {
        return true;
    }
    if let Some(blocked) = blocked_users
        && !peer_pubkey_hex.is_empty()
    {
        let lower = peer_pubkey_hex.to_ascii_lowercase();
        if blocked.contains(peer_pubkey_hex) || blocked.contains(&lower) {
            return true;
        }
    }
    false
}

/// Grouped reaction pill ready for memoized rendering in `MarmotMessageRow`
/// with per-reactor remote-fetch withholding precomputed (`P2-41`).
#[derive(Clone, Debug, PartialEq)]
pub struct GroupedReaction {
    pub emoji: String,
    pub count: usize,
    pub custom_imeta: Option<MarmotMediaAttachment>,
    /// True when the winning `custom_imeta` must not auto-fetch (either the
    /// message/group withholds remote fetches OR every reactor supplying an
    /// attachment is blocked/withheld).
    pub withhold_custom_imeta: bool,
    pub own_reaction_event_id: Option<String>,
}

/// Group reactions by display emoji key while enforcing per-reactor remote-fetch
/// withholding (`P2-41`): prefers a non-withheld reactor's `custom_imeta` over
/// a blocked reactor's `custom_imeta` so a blocked user reacting first can
/// never poison the reaction pill or trigger an unauthorized media fetch.
pub fn group_reactions_with_privacy(
    reactions: &[ReactionEntry],
    our_pubkey_hex: &str,
    row_withhold_remote: bool,
    group_withhold_remote: bool,
    blocked_users: Option<&HashSet<String>>,
    is_authenticated: bool,
) -> Vec<GroupedReaction> {
    let mut grouped: Vec<GroupedReaction> = Vec::new();
    for r in reactions {
        let key = if r.emoji == "+" {
            "👍".to_string()
        } else {
            r.emoji.clone()
        };
        let is_own_rxn = !our_pubkey_hex.is_empty()
            && r.sender_pubkey_hex.eq_ignore_ascii_case(our_pubkey_hex);
        let rxn_withhold = row_withhold_remote
            || withholds_peer_remote_fetches(
                group_withhold_remote,
                &r.sender_pubkey_hex,
                blocked_users,
                is_authenticated,
            );
        if let Some(existing) = grouped.iter_mut().find(|g| g.emoji == key) {
            existing.count += 1;
            if is_own_rxn && existing.own_reaction_event_id.is_none() {
                existing.own_reaction_event_id = Some(r.event_id.clone());
            }
            if r.custom_imeta.is_some()
                && (existing.custom_imeta.is_none()
                    || (existing.withhold_custom_imeta && !rxn_withhold))
            {
                existing.custom_imeta = r.custom_imeta.clone();
                existing.withhold_custom_imeta = rxn_withhold;
            }
        } else {
            grouped.push(GroupedReaction {
                emoji: key,
                count: 1,
                custom_imeta: r.custom_imeta.clone(),
                withhold_custom_imeta: rxn_withhold,
                own_reaction_event_id: is_own_rxn.then(|| r.event_id.clone()),
            });
        }
    }
    grouped
}

/// Extract deduplicated, punycode- and BiDi-safe untrusted host labels for an
/// external-tree (`0xF2E1`) Welcome's `ratchet_tree_urls` (`W2-P1-12`).
///
/// Any dial-safe public HTTPS locator whose canonical origin is NOT in
/// `trusted_servers` is returned so the UI can warn the user and require
/// explicit consent before contacting that host.
pub fn untrusted_ratchet_tree_hosts(urls: &[String], trusted_servers: &[String]) -> Vec<String> {
    nostrblue_protocol::marmot_types::untrusted_ratchet_tree_hosts(urls, trusted_servers)
}

/// Format an untrusted remote host label (`host` or `host:port`) for explicit
/// click-to-load / `0xF2E1` prompts, displaying BOTH Unicode and ASCII punycode
/// whenever they differ, stripping Unicode BiDi/control characters, and
/// wrapping in LTR isolation marks (`\u{2066}...\u{2069}`).
pub fn format_untrusted_host_display(raw_url: &str) -> Option<String> {
    nostrblue_protocol::marmot_types::format_untrusted_host_display(raw_url)
}

/// Format a message JSON snapshot for the "View event data" inspector,
/// unconditionally redacting `media_secret_hex` and masking raw tags/content
/// on tombstoned messages so deleted metadata or epoch media keys never leak.
pub fn format_event_inspector_json(
    msg: &DecryptedMarmotMessage,
    is_deleted: bool,
) -> String {
    serde_json::to_string_pretty(&msg.to_redacted_inspector_value(is_deleted))
        .unwrap_or_else(|_| "{}".to_string())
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

    #[test]
    fn poll_validation_enforces_choice_limits_window_revisions_and_withdrawals() {
        let poll_id = "11".repeat(32);
        let multi_poll_id = "22".repeat(32);
        let alice = "aa".repeat(32);
        let bob = "bb".repeat(32);
        let carol = "cc".repeat(32);

        let single_poll = msg(
            &poll_id,
            KIND_INNER_POLL,
            &alice,
            "Lunch?",
            vec![
                vec!["option".into(), "opt1".into(), "Tacos".into()],
                vec!["option".into(), "opt2".into(), "Ramen".into()],
                vec!["polltype".into(), "singlechoice".into()],
                vec!["endsAt".into(), "200".into()],
            ],
            100,
        );

        let multi_poll = msg(
            &multi_poll_id,
            KIND_INNER_POLL,
            &alice,
            "Toppings?",
            vec![
                vec!["option".into(), "opt1".into(), "Cheese".into()],
                vec!["option".into(), "opt2".into(), "Mushrooms".into()],
                vec!["polltype".into(), "multiplechoice".into()],
                vec!["endsAt".into(), "200".into()],
            ],
            100,
        );

        // 1. Pre-creation vote must be rejected.
        let v_early = msg(
            &"01".repeat(32),
            KIND_INNER_POLL_RESPONSE,
            &bob,
            "",
            vec![
                vec!["e".into(), poll_id.clone()],
                vec!["response".into(), "opt1".into()],
            ],
            99,
        );
        // 2. Post-deadline vote must be rejected.
        let v_late = msg(
            &"02".repeat(32),
            KIND_INNER_POLL_RESPONSE,
            &bob,
            "",
            vec![
                vec!["e".into(), poll_id.clone()],
                vec!["response".into(), "opt1".into()],
            ],
            201,
        );
        // 3. Single-choice ballot stuffing (2 distinct options or duplicate option) must be rejected.
        let v_stuffed_multi = msg(
            &"03".repeat(32),
            KIND_INNER_POLL_RESPONSE,
            &bob,
            "",
            vec![
                vec!["e".into(), poll_id.clone()],
                vec!["response".into(), "opt1".into()],
                vec!["response".into(), "opt2".into()],
            ],
            110,
        );
        let v_stuffed_dup = msg(
            &"04".repeat(32),
            KIND_INNER_POLL_RESPONSE,
            &bob,
            "",
            vec![
                vec!["e".into(), poll_id.clone()],
                vec!["response".into(), "opt1".into()],
                vec!["response".into(), "opt1".into()],
            ],
            111,
        );
        // 4. Unknown option ID must be rejected.
        let v_unknown = msg(
            &"05".repeat(32),
            KIND_INNER_POLL_RESPONSE,
            &bob,
            "",
            vec![
                vec!["e".into(), poll_id.clone()],
                vec!["response".into(), "opt99".into()],
            ],
            112,
        );
        // 5. Valid initial vote for Bob at t=120, rev=1, followed by same-second rev=2 override.
        let v_bob_r1 = msg(
            &"06".repeat(32),
            KIND_INNER_POLL_RESPONSE,
            &bob,
            "",
            vec![
                vec!["e".into(), poll_id.clone()],
                vec![POLL_REVISION_TAG.into(), "1".into()],
                vec!["response".into(), "opt1".into()],
            ],
            120,
        );
        let v_bob_r2 = msg(
            &"07".repeat(32),
            KIND_INNER_POLL_RESPONSE,
            &bob,
            "",
            vec![
                vec!["e".into(), poll_id.clone()],
                vec![POLL_REVISION_TAG.into(), "2".into()],
                vec!["response".into(), "opt2".into()],
            ],
            120,
        );
        // 6. Unstamped empty withdrawal must be rejected; stamped rev=2 withdrawal must remove vote
        // even when older vote arrives later in the slice.
        let v_carol_vote = msg(
            &"08".repeat(32),
            KIND_INNER_POLL_RESPONSE,
            &carol,
            "",
            vec![
                vec!["e".into(), poll_id.clone()],
                vec![POLL_REVISION_TAG.into(), "1".into()],
                vec!["response".into(), "opt1".into()],
            ],
            150,
        );
        let v_carol_unstamped_empty = msg(
            &"09".repeat(32),
            KIND_INNER_POLL_RESPONSE,
            &carol,
            "",
            vec![vec!["e".into(), poll_id.clone()]],
            160,
        );
        let v_carol_withdraw = msg(
            &"0a".repeat(32),
            KIND_INNER_POLL_RESPONSE,
            &carol,
            "",
            vec![
                vec!["e".into(), poll_id.clone()],
                vec![POLL_REVISION_TAG.into(), "2".into()],
            ],
            160,
        );
        // 7. Multi-choice poll accepts both valid options at exact deadline `created_at == ends_at`,
        // but rejects duplicate option tags.
        let v_multi_ok = msg(
            &"0b".repeat(32),
            KIND_INNER_POLL_RESPONSE,
            &bob,
            "",
            vec![
                vec!["e".into(), multi_poll_id.clone()],
                vec![POLL_REVISION_TAG.into(), "1".into()],
                vec!["response".into(), "opt1".into()],
                vec!["response".into(), "opt2".into()],
            ],
            200,
        );
        let v_multi_dup = msg(
            &"0c".repeat(32),
            KIND_INNER_POLL_RESPONSE,
            &carol,
            "",
            vec![
                vec!["e".into(), multi_poll_id.clone()],
                vec!["response".into(), "opt1".into()],
                vec!["response".into(), "opt1".into()],
            ],
            190,
        );

        // Intentionally deliver Carol's stamped withdrawal BEFORE her older vote to verify watermark.
        let idx = GroupMessageIndex::build(
            &[
                single_poll,
                multi_poll,
                v_early,
                v_late,
                v_stuffed_multi,
                v_stuffed_dup,
                v_unknown,
                v_bob_r2,
                v_bob_r1,
                v_carol_withdraw,
                v_carol_unstamped_empty,
                v_carol_vote,
                v_multi_ok,
                v_multi_dup,
            ],
            150,
        );

        let single_votes = idx.poll_votes.get(&poll_id).expect("single poll has bob's vote");
        assert_eq!(single_votes.len(), 1);
        assert_eq!(single_votes.get(&bob), Some(&vec!["opt2".to_string()]));
        assert!(!single_votes.contains_key(&carol));
        assert_eq!(idx.latest_poll_vote_revision(&poll_id, &bob), 2);
        assert_eq!(idx.latest_poll_vote_revision(&poll_id, &carol), 2);

        let multi_votes = idx
            .poll_votes
            .get(&multi_poll_id)
            .expect("multi poll has bob's vote");
        assert_eq!(multi_votes.len(), 1);
        assert_eq!(
            multi_votes.get(&bob),
            Some(&vec!["opt1".to_string(), "opt2".to_string()])
        );
        assert!(!multi_votes.contains_key(&carol));
    }

    #[test]
    fn event_inspector_json_redacts_media_secret_hex() {
        let secret = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let mut m = msg("ev-media", KIND_INNER_CHAT_RUMOR, "alice", "photo", vec![], 100);
        m.media_secret_hex = Some(secret.to_string());
        let active = format_event_inspector_json(&m, false);
        assert!(!active.contains(secret));
        assert!(!active.contains("media_secret_hex"));
        assert!(active.contains("\"has_media_secret\": true"));
        let deleted = format_event_inspector_json(&m, true);
        assert!(!deleted.contains(secret));
        assert!(!deleted.contains("media_secret_hex"));
    }

    #[test]
    fn phase2_withholds_remote_fetches_fail_closed_and_privacy_wall() {
        let base_group = |pending: bool, removed: bool, disbanded: bool, members: Vec<&str>| {
            MarmotGroupSummary {
                mls_group_id_hex: "aa".repeat(32),
                nostr_group_id_hex: "bb".repeat(32),
                past_nostr_group_ids: Vec::new(),
                name: "Test".to_string(),
                description: String::new(),
                admin_pubkeys: vec!["me".to_string()],
                relays: Vec::new(),
                epoch: 1,
                members: members.into_iter().map(String::from).collect(),
                lifecycle: if disbanded {
                    nostrblue_protocol::marmot_types::GroupLifecycle::Disbanded
                } else {
                    nostrblue_protocol::marmot_types::GroupLifecycle::Active
                },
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
                is_removed: removed,
                is_unrecoverable: false,
                pending_confirmation: pending,
                welcomer_pubkey_hex: None,
                quarantined_reason: None,
                has_pending_commit: false,
                reinit_successor_group_id_hex: None,
                member_device_counts: Vec::new(),
            }
        };
        let empty = std::collections::HashSet::new();
        let mut blocked = std::collections::HashSet::new();
        blocked.insert("mallory".to_string());

        let pending_g = base_group(true, false, false, vec!["me", "alice"]);
        assert!(withholds_remote_fetches(&pending_g, "me", Some("alice"), Some(&empty), true));

        let removed_g = base_group(false, true, false, vec!["me", "alice"]);
        assert!(withholds_remote_fetches(&removed_g, "me", Some("alice"), Some(&empty), true));

        let disbanded_g = base_group(false, false, true, vec!["me", "alice"]);
        assert!(withholds_remote_fetches(&disbanded_g, "me", Some("alice"), Some(&empty), true));

        // Fail-closed while signed-in user's mute/block list is still hydrating (`None`).
        let active_g = base_group(false, false, false, vec!["me", "alice", "bob"]);
        assert!(withholds_remote_fetches(&active_g, "me", Some("alice"), None, true));

        // Active group with hydrated empty block list allows fetches.
        assert!(!withholds_remote_fetches(&active_g, "me", Some("alice"), Some(&empty), true));

        // Blocked sender in multi-member group withheld.
        assert!(withholds_remote_fetches(&active_g, "me", Some("mallory"), Some(&blocked), true));

        // 1:1 DM with blocked peer withheld even for group-level fetches (`sender = None`).
        let dm_blocked = base_group(false, false, false, vec!["me", "mallory"]);
        assert!(withholds_remote_fetches(&dm_blocked, "me", None, Some(&blocked), true));
    }

    #[test]
    fn phase2_format_untrusted_host_display_punycode_and_bidi_isolated() {
        // IDN host displays BOTH Unicode and ASCII punycode when they differ, wrapped in LTR isolation.
        let puny = format_untrusted_host_display("https://xn--pple-43d.example:8443/blob.png")
            .expect("punycode host");
        assert_eq!(
            puny,
            "\u{2066}\u{0430}pple.example:8443 (xn--pple-43d.example:8443)\u{2069}"
        );

        let plain = format_untrusted_host_display("https://cdn.example.com/a.jpg")
            .expect("plain host");
        assert_eq!(plain, "\u{2066}cdn.example.com\u{2069}");
    }

    #[test]
    fn p1_33_untrusted_ratchet_tree_hosts_flags_only_untrusted_public_https_origins() {
        let trusted = vec![
            "https://blossom.trusted.example".to_string(),
            "https://group.blossom.example:8443".to_string(),
        ];
        let urls = vec![
            "https://blossom.trusted.example/abcd".to_string(),
            "https://group.blossom.example:8443/ef01".to_string(),
            "https://untrusted.evil.example/tree".to_string(),
            "https://untrusted.evil.example/mirror".to_string(),
            "https://xn--pple-43d.example:9443/tree".to_string(),
            "http://insecure.example/tree".to_string(),
            "https://127.0.0.1/local".to_string(),
        ];
        let untrusted = untrusted_ratchet_tree_hosts(&urls, &trusted);
        assert_eq!(
            untrusted,
            vec![
                "\u{2066}untrusted.evil.example\u{2069}".to_string(),
                "\u{2066}\u{0430}pple.example:9443 (xn--pple-43d.example:9443)\u{2069}".to_string(),
            ]
        );
    }

    #[test]
    fn p2_41_group_reactions_with_privacy_withholds_blocked_reactor_and_prefers_unblocked_imeta() {
        let blocked_att = MarmotMediaAttachment {
            version: "encrypted-media-v2".to_string(),
            locators: vec![(
                "blossom-v1".to_string(),
                "https://evil.example/blocked".to_string(),
            )],
            ciphertext_sha256: "11".repeat(32),
            plaintext_sha256: "22".repeat(32),
            nonce_hex: "33".repeat(12),
            media_type: "image/png".to_string(),
            filename: "wave.png".to_string(),
            dim: None,
            thumbhash: None,
        };
        let clean_att = MarmotMediaAttachment {
            version: "encrypted-media-v2".to_string(),
            locators: vec![(
                "blossom-v1".to_string(),
                "https://trusted.example/clean".to_string(),
            )],
            ciphertext_sha256: "44".repeat(32),
            plaintext_sha256: "55".repeat(32),
            nonce_hex: "66".repeat(12),
            media_type: "image/png".to_string(),
            filename: "wave.png".to_string(),
            dim: None,
            thumbhash: None,
        };
        let mut blocked = HashSet::new();
        blocked.insert("mallory".to_string());

        // Case 1: Only blocked reactor attached custom_imeta -> must withhold.
        let only_blocked = vec![ReactionEntry {
            event_id: "rx1".to_string(),
            sender_pubkey_hex: "mallory".to_string(),
            emoji: ":wave:".to_string(),
            custom_shortcode: Some("wave".to_string()),
            custom_imeta: Some(blocked_att.clone()),
            created_at: 100,
        }];
        let grouped_only =
            group_reactions_with_privacy(&only_blocked, "me", false, false, Some(&blocked), true);
        assert_eq!(grouped_only.len(), 1);
        assert!(grouped_only[0].withhold_custom_imeta);

        // Case 2: Blocked reactor reacted first, unblocked reactor reacted second ->
        // unblocked reactor's custom_imeta must replace the poisoned one and allow display.
        let mixed = vec![
            only_blocked[0].clone(),
            ReactionEntry {
                event_id: "rx2".to_string(),
                sender_pubkey_hex: "alice".to_string(),
                emoji: ":wave:".to_string(),
                custom_shortcode: Some("wave".to_string()),
                custom_imeta: Some(clean_att.clone()),
                created_at: 101,
            },
        ];
        let grouped_mixed =
            group_reactions_with_privacy(&mixed, "me", false, false, Some(&blocked), true);
        assert_eq!(grouped_mixed.len(), 1);
        assert_eq!(grouped_mixed[0].count, 2);
        assert!(!grouped_mixed[0].withhold_custom_imeta);
        assert_eq!(
            grouped_mixed[0]
                .custom_imeta
                .as_ref()
                .map(|a| a.ciphertext_sha256.as_str()),
            Some(clean_att.ciphertext_sha256.as_str())
        );
    }

    #[test]
    fn w2_p1_14_scrubbed_tombstones_are_excluded_from_message_index() {
        let mut expired = msg("aa", KIND_INNER_CHAT_RUMOR, "alice", "secret", vec![], 100);
        expired.expires_at = Some(150);
        expired.scrub_expired_in_place();
        let active = msg("bb", KIND_INNER_CHAT_RUMOR, "alice", "hello", vec![], 110);
        let idx = GroupMessageIndex::build(&[expired, active], 120);
        assert!(!idx.by_id.contains_key("aa"));
        assert!(idx.by_id.contains_key("bb"));
    }

    #[test]
    fn p2_40_withholds_peer_remote_fetches_blocks_unhydrated_and_blocked_reactors() {
        let empty = std::collections::HashSet::new();
        let mut blocked = std::collections::HashSet::new();
        blocked.insert("mallory".to_string());

        // Group-level privacy wall always propagates.
        assert!(withholds_peer_remote_fetches(true, "alice", Some(&empty), true));
        // Authenticated user with unhydrated block list fails closed.
        assert!(withholds_peer_remote_fetches(false, "alice", None, true));
        // Blocked peer withheld even when group itself allows fetches.
        assert!(withholds_peer_remote_fetches(false, "MALLORY", Some(&blocked), true));
        // Non-blocked peer allowed once hydrated.
        assert!(!withholds_peer_remote_fetches(false, "alice", Some(&blocked), true));
    }

    #[test]
    fn phase4_reaction_retraction_case_insensitive_ids_and_retention_labels() {
        let base_id = "AA".repeat(32);
        let rxn_id = "BB".repeat(32);
        let del_id = "CC".repeat(32);
        let edit_a = "DD".repeat(32);
        let edit_b = "EE".repeat(32);

        let msgs = vec![
            msg(&base_id, KIND_INNER_CHAT_RUMOR, "alice", "v0", vec![], 100),
            msg(
                &rxn_id,
                KIND_INNER_REACTION,
                "bob",
                "🔥",
                vec![vec!["e".to_string(), base_id.to_ascii_lowercase()]],
                101,
            ),
            // Same-second edits tie-break deterministically by lowercase event_id ("ee..." > "dd...").
            msg(
                &edit_b,
                KIND_INNER_EDIT,
                "alice",
                "v2-winner",
                vec![vec!["e".to_string(), base_id.clone()]],
                105,
            ),
            msg(
                &edit_a,
                KIND_INNER_EDIT,
                "alice",
                "v1-earlier-tie",
                vec![vec!["e".to_string(), base_id.clone()]],
                105,
            ),
            // Bob retracts his own `kind 7` reaction via `kind 5` deletion.
            msg(
                &del_id,
                KIND_INNER_DELETE,
                "bob",
                "",
                vec![vec!["e".to_string(), rxn_id.to_ascii_lowercase()]],
                106,
            ),
        ];

        let idx = GroupMessageIndex::build(&msgs, 200);
        let base_lower = base_id.to_ascii_lowercase();
        assert_eq!(
            idx.effective_content(&msgs[0]),
            Some("v2-winner"),
            "mixed-case target IDs and same-second edits must resolve deterministically"
        );
        assert!(
            idx.reactions
                .get(&base_lower)
                .is_none_or(|list| list.is_empty()),
            "author kind-5 deletion targeting a kind-7 reaction must retract the reaction"
        );

        assert_eq!(format_retention_label(0), "Off");
        assert_eq!(format_retention_label(60), "1m");
        assert_eq!(format_retention_label(300), "5m");
        assert_eq!(format_retention_label(3_600), "1h");
        assert_eq!(format_retention_label(86_400), "24h");
        assert_eq!(format_retention_label(365 * 86_400), "1y");
    }
}
