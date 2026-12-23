//! Code Activity Service
//!
//! Tracks user and network activity in the code section across NIP-34 repositories,
//! issues, patches (`1617`), branch PRs (`1618`), structured NIP-22 & legacy `9807`
//! reviews, repo-scoped comments, status updates, and NIP-C0 code snippets.
use nostr_sdk::prelude::*;
use std::collections::HashMap;
use std::fmt;

use crate::platform::timestamp::now_secs;
use crate::services::git_hosting::relay_routing::{
    dedup_addressable_events, fetch_code_events_with_db_merge,
};
use crate::stores::auth_store;
use crate::stores::nostr_client::FetchProfile;
use crate::utils::nip34::{PullRequest, Repository, REVIEW_LABEL_NAMESPACE};

/// Check if an event has an "a" tag referencing a repository (Kind 30617)
fn has_repo_tag(event: &Event) -> bool {
    event.tags.iter().any(|t| {
        let v = t.as_slice();
        v.len() >= 2 && v[0] == "a" && v[1].starts_with("30617:")
    })
}

fn activity_kinds() -> Vec<Kind> {
    vec![
        Kind::GitRepoAnnouncement,
        Kind::GitIssue,
        Kind::GitPatch,
        Kind::GitPullRequest,
        Kind::Custom(9807),
        Kind::Comment,
        Kind::GitReply,
        Kind::GitStatusOpen,
        Kind::GitStatusApplied,
        Kind::GitStatusClosed,
        Kind::GitStatusDraft,
        Kind::CodeSnippet,
    ]
}

/// Types of code activities
#[derive(Debug, Clone, PartialEq)]
pub enum ActivityType {
    RepoCreated,
    IssueOpened,
    PullRequestOpened,
    ReviewSubmitted,
    CommentPosted,
    StatusChanged,
    SnippetCreated,
}

impl fmt::Display for ActivityType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RepoCreated => write!(f, "Created repository"),
            Self::IssueOpened => write!(f, "Opened issue"),
            Self::PullRequestOpened => write!(f, "Opened pull request"),
            Self::ReviewSubmitted => write!(f, "Submitted review"),
            Self::CommentPosted => write!(f, "Posted comment"),
            Self::StatusChanged => write!(f, "Changed status"),
            Self::SnippetCreated => write!(f, "Created snippet"),
        }
    }
}

/// A single activity entry
#[derive(Debug, Clone, PartialEq)]
pub struct Activity {
    pub activity_type: ActivityType,
    pub title: String,
    pub event_id: String,
    pub author: String,
    pub repository_naddr: Option<String>,
    pub created_at: u64,
}

impl Activity {
    /// Parse an event into an Activity, returning None if the kind is unrecognized.
    pub fn from_event(event: &Event) -> Option<Self> {
        let kind = event.kind;

        let repo_naddr = event.tags.iter().find_map(|t| {
            if let Ok(Nip01Tag::Coordinate { coordinate, .. }) = Nip01Tag::try_from(t)
                && coordinate.kind == Kind::GitRepoAnnouncement
            {
                return Nip19Coordinate::new(coordinate, vec![])
                    .to_bech32()
                    .ok()
                    .filter(|s| !s.is_empty());
            }
            None
        });

        let has_review_ns = event.tags.iter().any(|t| {
            let v = t.as_slice();
            v.len() >= 2 && v[0] == "L" && v[1] == REVIEW_LABEL_NAMESPACE
        });

        let (activity_type, title, resolved_repo_naddr) = if kind == Kind::GitRepoAnnouncement {
            let repo = Repository::from_event(event)?;
            if repo.deleted {
                return None;
            }
            let naddr = (!repo.naddr.is_empty()).then_some(repo.naddr.clone());
            (
                ActivityType::RepoCreated,
                repo.display_name().to_string(),
                naddr,
            )
        } else if kind == Kind::GitIssue {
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
            (ActivityType::IssueOpened, subject, repo_naddr)
        } else if kind == Kind::GitPatch || kind == Kind::GitPullRequest {
            let subject = PullRequest::from_event(event)
                .map(|pr| pr.display_title())
                .unwrap_or_else(|| "Untitled PR".to_string());
            (ActivityType::PullRequestOpened, subject, repo_naddr)
        } else if kind == Kind::Custom(9807) || (kind == Kind::Comment && has_review_ns) {
            (
                ActivityType::ReviewSubmitted,
                "Code review".to_string(),
                repo_naddr,
            )
        } else if kind == Kind::Comment || kind == Kind::GitReply {
            // Only treat comments referencing a repo (30617:) as code comments
            repo_naddr.as_ref()?;
            (ActivityType::CommentPosted, "Comment".to_string(), repo_naddr)
        } else if kind == Kind::GitStatusOpen
            || kind == Kind::GitStatusApplied
            || kind == Kind::GitStatusClosed
            || kind == Kind::GitStatusDraft
        {
            (
                ActivityType::StatusChanged,
                "Status update".to_string(),
                repo_naddr,
            )
        } else if kind == Kind::CodeSnippet {
            // NIP-C0 uses `"name"` (with fallback to `"title"` / `"description"`).
            let snippet_name = event
                .tags
                .iter()
                .find_map(|t| {
                    let v = t.as_slice();
                    if v.len() >= 2 && v[0] == "name" && !v[1].trim().is_empty() {
                        Some(v[1].to_string())
                    } else {
                        None
                    }
                })
                .or_else(|| {
                    event.tags.iter().find_map(|t| {
                        let v = t.as_slice();
                        if v.len() >= 2
                            && (v[0] == "title" || v[0] == "description")
                            && !v[1].trim().is_empty()
                        {
                            Some(v[1].to_string())
                        } else {
                            None
                        }
                    })
                })
                .unwrap_or_else(|| "Code Snippet".to_string());
            (ActivityType::SnippetCreated, snippet_name, repo_naddr)
        } else {
            return None;
        };

        Some(Self {
            activity_type,
            title,
            event_id: event.id.to_hex(),
            author: event.pubkey.to_hex(),
            repository_naddr: resolved_repo_naddr,
            created_at: event.created_at.as_secs(),
        })
    }
}

/// Fetch recent activity for a user
pub async fn fetch_user_activity(
    pubkey: &PublicKey,
    limit: usize,
) -> Result<Vec<Activity>, String> {
    let fetch_limit = (limit * 3).max(limit + 15);
    let filter = Filter::new()
        .kinds(activity_kinds())
        .author(*pubkey)
        .limit(fetch_limit);

    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Slow)
        .await
        .map_err(|e| format!("Failed to fetch activity: {e}"))?;

    let mut activities: Vec<Activity> = events.iter().filter_map(Activity::from_event).collect();
    activities.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    activities.truncate(limit);
    Ok(activities)
}

/// Weekly contribution data for heatmap
#[derive(Debug, Clone, PartialEq)]
pub struct ContributionWeek {
    pub days: [u32; 7],  // Sun=0 through Sat=6 counts
    pub week_start: u64, // Unix timestamp of the Sunday starting this week
}

/// Fetch 52 weeks of contribution data for a user's code activity.
pub async fn fetch_contribution_graph(pubkey: &PublicKey) -> Result<Vec<ContributionWeek>, String> {
    let now = now_secs();
    let seconds_per_day: u64 = 86400;
    let seconds_per_week: u64 = 7 * seconds_per_day;

    let days_since_epoch = now / seconds_per_day;
    let current_weekday = (days_since_epoch + 4) % 7; // 0=Sun
    let current_week_start = (days_since_epoch - current_weekday) * seconds_per_day;
    let graph_start = current_week_start.saturating_sub(51 * seconds_per_week);

    let filter = Filter::new()
        .kinds(activity_kinds())
        .author(*pubkey)
        .since(Timestamp::from(graph_start));

    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Slow)
        .await
        .map_err(|e| format!("Failed to fetch contribution data: {e}"))?;

    let mut weeks: Vec<ContributionWeek> = (0..52)
        .map(|i| ContributionWeek {
            days: [0; 7],
            week_start: graph_start + i as u64 * seconds_per_week,
        })
        .collect();

    for event in &events {
        if event.kind == Kind::Comment && !has_repo_tag(event) {
            continue;
        }
        let ts = event.created_at.as_secs();
        if ts < graph_start {
            continue;
        }
        let offset = ts - graph_start;
        let week_index = (offset / seconds_per_week) as usize;
        if week_index >= 52 {
            continue;
        }
        let day_in_week = ((offset % seconds_per_week) / seconds_per_day) as usize;
        if day_in_week < 7 {
            weeks[week_index].days[day_in_week] += 1;
        }
    }

    Ok(weeks)
}

/// Fetch activity for the current authenticated user
pub async fn fetch_my_activity(limit: usize) -> Result<Vec<Activity>, String> {
    let pubkey_hex = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey =
        PublicKey::from_hex(&pubkey_hex).map_err(|e| format!("Invalid public key: {e}"))?;
    fetch_user_activity(&pubkey, limit).await
}

/// A developer's contribution summary for ranking
#[derive(Debug, Clone, PartialEq)]
pub struct TopDeveloper {
    pub pubkey: String,
    pub contribution_count: usize,
}

/// Platform-wide stats
#[derive(Debug, Clone, PartialEq)]
pub struct PlatformStats {
    pub total_repos: usize,
    pub total_issues: usize,
    pub total_prs: usize,
    pub total_snippets: usize,
    /// Whether the counts are approximate (capped by relay limits)
    pub approximate: bool,
}

/// Fetch trending repositories (deduplicated recent announcements in last 7 days,
/// filtering out tombstones and unusable-only clone URLs).
pub async fn fetch_trending_repositories(limit: usize) -> Result<Vec<Repository>, String> {
    let now = now_secs();
    let seven_days_ago = now.saturating_sub(7 * 24 * 60 * 60);

    let filter = Filter::new()
        .kind(Kind::GitRepoAnnouncement)
        .since(Timestamp::from(seven_days_ago))
        .limit(200);

    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Discovery)
        .await
        .map_err(|e| format!("Failed to fetch trending repositories: {e}"))?;
    let deduped = dedup_addressable_events(events);

    let mut repos: Vec<Repository> = deduped
        .iter()
        .filter_map(Repository::from_event)
        .filter(|r| !r.is_deleted_or_archived() && !r.has_unusable_clones_only())
        .collect();

    repos.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    repos.truncate(limit);
    Ok(repos)
}

/// Fetch top developers by contribution count (last 30 days)
pub async fn fetch_top_developers(limit: usize) -> Result<Vec<TopDeveloper>, String> {
    let now = now_secs();
    let thirty_days_ago = now.saturating_sub(30 * 24 * 60 * 60);

    let filter = Filter::new()
        .kinds(activity_kinds())
        .since(Timestamp::from(thirty_days_ago))
        .limit(500);

    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Slow)
        .await
        .map_err(|e| format!("Failed to fetch developer activity: {e}"))?;

    let mut counts: HashMap<String, usize> = HashMap::new();
    for event in &events {
        if event.kind == Kind::Comment && !has_repo_tag(event) {
            continue;
        }
        *counts.entry(event.pubkey.to_hex()).or_insert(0) += 1;
    }

    let mut developers: Vec<TopDeveloper> = counts
        .into_iter()
        .map(|(pubkey, contribution_count)| TopDeveloper {
            pubkey,
            contribution_count,
        })
        .collect();

    developers.sort_by_key(|b| std::cmp::Reverse(b.contribution_count));
    developers.truncate(limit);
    Ok(developers)
}

/// Fetch recent global activity (all users), overfetching to account for
/// non-code `Kind::Comment` events filtered out client-side.
pub async fn fetch_recent_global_activity(limit: usize) -> Result<Vec<Activity>, String> {
    let fetch_limit = (limit * 3).max(limit + 20);
    let filter = Filter::new().kinds(activity_kinds()).limit(fetch_limit);

    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Slow)
        .await
        .map_err(|e| format!("Failed to fetch global activity: {e}"))?;

    let mut activities: Vec<Activity> = events.iter().filter_map(Activity::from_event).collect();
    activities.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    activities.truncate(limit);
    Ok(activities)
}

/// Fetch platform-wide stats across repositories (deduplicated), issues,
/// PRs (`1617` + `1618`), and snippets.
pub async fn fetch_platform_stats() -> Result<PlatformStats, String> {
    let repo_filter = Filter::new().kind(Kind::GitRepoAnnouncement).limit(1000);
    let issue_filter = Filter::new().kind(Kind::GitIssue).limit(1000);
    let pr_filter = Filter::new()
        .kinds(vec![Kind::GitPatch, Kind::GitPullRequest])
        .limit(1000);
    let snippet_filter = Filter::new().kind(Kind::CodeSnippet).limit(1000);

    let (repos, issues, prs, snippets) = futures::join!(
        fetch_code_events_with_db_merge(repo_filter, &[], FetchProfile::Discovery),
        fetch_code_events_with_db_merge(issue_filter, &[], FetchProfile::Discovery),
        fetch_code_events_with_db_merge(pr_filter, &[], FetchProfile::Discovery),
        fetch_code_events_with_db_merge(snippet_filter, &[], FetchProfile::Discovery),
    );

    let deduped_repos = dedup_addressable_events(repos.unwrap_or_default());
    let live_repo_count = deduped_repos
        .iter()
        .filter_map(Repository::from_event)
        .filter(|r| !r.deleted)
        .count();

    Ok(PlatformStats {
        total_repos: live_repo_count,
        total_issues: issues.unwrap_or_default().len(),
        total_prs: prs.unwrap_or_default().len(),
        total_snippets: snippets.unwrap_or_default().len(),
        approximate: true,
    })
}
