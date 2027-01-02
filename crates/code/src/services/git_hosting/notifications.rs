//! Code Notification Service
//!
//! Tracks code-related events for user notifications across NIP-34 issues,
//! patches (`1617`), branch PRs (`1618`), structured NIP-22 & legacy `9807`
//! reviews, code-scoped comments (`1111`/`1622`), and status updates (`1630-1633`).
use nostrblue_protocol::CompactSortExt;
use nostr_sdk::prelude::*;
use std::fmt;

use crate::services::git_hosting::relay_routing::fetch_code_events_with_db_merge;
use crate::stores::auth_store;
use crate::stores::nostr_client::FetchProfile;
use crate::utils::nip34::{PullRequest, REVIEW_LABEL_NAMESPACE};

/// Types of code notifications
#[derive(Debug, Clone, PartialEq)]
pub enum CodeNotificationType {
    IssueOpened,
    PullRequestOpened,
    ReviewReceived,
    Mentioned,
    StatusChanged,
    CommentAdded,
}

impl fmt::Display for CodeNotificationType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IssueOpened => write!(f, "New Issue"),
            Self::PullRequestOpened => write!(f, "New Pull Request"),
            Self::ReviewReceived => write!(f, "Review Received"),
            Self::Mentioned => write!(f, "Mentioned"),
            Self::StatusChanged => write!(f, "Status Changed"),
            Self::CommentAdded => write!(f, "New Comment"),
        }
    }
}

/// A code notification
#[derive(Debug, Clone, PartialEq)]
pub struct CodeNotification {
    pub notification_type: CodeNotificationType,
    pub title: String,
    pub summary: String,
    pub event_id: String,
    pub parent_event_id: Option<String>,
    pub parent_kind: Option<u16>,
    pub author_pubkey: String,
    /// Canonical bech32 `naddr1...` when the event references a `30617:` repo.
    pub repository_naddr: Option<String>,
    pub created_at: u64,
    pub read: bool,
}

fn is_code_parent_kind(k: u16) -> bool {
    matches!(k, 1617 | 1618 | 1621 | 9805 | 30023 | 30617)
}

fn encode_repo_naddr_from_a_tag(event: &Event) -> Option<String> {
    event.tags.iter().find_map(|t| {
        if let Ok(Nip01Tag::Coordinate { coordinate, .. }) = Nip01Tag::try_from(t)
            && coordinate.kind == Kind::GitRepoAnnouncement
        {
            return Nip19Coordinate::new(coordinate, vec![])
                .to_bech32()
                .ok()
                .filter(|s| !s.is_empty());
        }
        None
    })
}

impl CodeNotification {
    /// Create from a Nostr event, strictly filtering Kind 1111 comments to
    /// code-related targets so general social comments never leak into `/code/notifications`.
    pub fn from_event(event: &Event, user_pubkey: &str) -> Option<Self> {
        let kind = event.kind;
        let repo_naddr = encode_repo_naddr_from_a_tag(event);
        let parent_kind = event.tags.iter().find_map(|t| {
            let v = t.as_slice();
            if v.len() >= 2 && (v[0] == "K" || v[0] == "k") {
                v[1].parse::<u16>().ok()
            } else {
                None
            }
        });
        let parent_event_id = event.tags.iter().find_map(|t| {
            let v = t.as_slice();
            if v.len() >= 2 && (v[0] == "E" || v[0] == "e") {
                Some(v[1].clone())
            } else {
                None
            }
        });

        let has_review_ns = event.tags.iter().any(|t| {
            let v = t.as_slice();
            v.len() >= 2 && v[0] == "L" && v[1] == REVIEW_LABEL_NAMESPACE
        });

        let (notification_type, title) = if kind == Kind::GitIssue {
            let subject = event
                .tags
                .iter()
                .find_map(|t| {
                    let v = t.as_slice();
                    if v.len() >= 2 && v[0] == "subject" && !v[1].trim().is_empty() {
                        Some(v[1].to_string())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| "Untitled Issue".to_string());
            (CodeNotificationType::IssueOpened, subject)
        } else if kind == Kind::GitPatch || kind == Kind::GitPullRequest {
            let subject = PullRequest::from_event(event)
                .map(|pr| pr.display_title())
                .unwrap_or_else(|| "Untitled PR".to_string());
            (CodeNotificationType::PullRequestOpened, subject)
        } else if kind == Kind::Custom(9807) || (kind == Kind::Comment && has_review_ns) {
            (
                CodeNotificationType::ReviewReceived,
                "Review on your PR".to_string(),
            )
        } else if kind == Kind::Comment || kind == Kind::GitReply {
            // Strictly scope Kind 1111 comments to NIP-34 repositories / code kinds.
            let is_code_scoped = repo_naddr.is_some()
                || parent_kind.is_some_and(is_code_parent_kind);
            if !is_code_scoped {
                return None;
            }
            // Distinguish direct comment on the user's item (`P` root author == user)
            // vs an inline mention (`p` tag without being root author, or `nostr:npub...` in content).
            let is_root_author = event.tags.iter().any(|t| {
                let v = t.as_slice();
                v.len() >= 2 && v[0] == "P" && v[1].eq_ignore_ascii_case(user_pubkey)
            });
            let is_mentioned_in_body = PublicKey::from_hex(user_pubkey)
                .ok()
                .and_then(|pk| pk.to_bech32().ok())
                .is_some_and(|npub| event.content.contains(&npub));
            if is_mentioned_in_body || (!is_root_author && kind == Kind::Comment) {
                (
                    CodeNotificationType::Mentioned,
                    "You were mentioned".to_string(),
                )
            } else {
                (
                    CodeNotificationType::CommentAdded,
                    "New comment".to_string(),
                )
            }
        } else if kind == Kind::GitStatusOpen
            || kind == Kind::GitStatusApplied
            || kind == Kind::GitStatusClosed
            || kind == Kind::GitStatusDraft
        {
            (
                CodeNotificationType::StatusChanged,
                "Status updated".to_string(),
            )
        } else {
            return None;
        };

        let content = event.content.to_string();
        let summary = if content.chars().count() > 100 {
            format!("{}...", content.chars().take(100).collect::<String>())
        } else {
            content
        };

        Some(Self {
            notification_type,
            title,
            summary,
            event_id: event.id.to_hex(),
            parent_event_id,
            parent_kind,
            author_pubkey: event.pubkey.to_hex(),
            repository_naddr: repo_naddr,
            created_at: event.created_at.as_secs(),
            read: false,
        })
    }
}

/// Fetch code notifications for the current user across user READ + NIP-34 discovery relays.
pub async fn fetch_code_notifications(limit: usize) -> Result<Vec<CodeNotification>, String> {
    let pubkey_hex = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::from_hex(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;

    // Overfetch since non-code Kind 1111 comments are filtered out client-side.
    let fetch_limit = (limit * 3).max(limit + 30);
    let filter = Filter::new()
        .kinds(vec![
            Kind::GitIssue,
            Kind::GitPatch,
            Kind::GitPullRequest,
            Kind::GitReply,
            Kind::Custom(9807),
            Kind::Comment,
            Kind::GitStatusOpen,
            Kind::GitStatusApplied,
            Kind::GitStatusClosed,
            Kind::GitStatusDraft,
        ])
        .custom_tag(SingleLetterTag::from_char('p').unwrap(), pubkey.to_hex())
        .limit(fetch_limit);

    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch notifications: {e}"))?;

    let mut notifications: Vec<CodeNotification> = events
        .iter()
        .filter(|e| !e.pubkey.to_hex().eq_ignore_ascii_case(&pubkey_hex))
        .filter_map(|e| CodeNotification::from_event(e, &pubkey_hex))
        .collect();

    notifications.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    notifications.truncate(limit);
    Ok(notifications)
}
