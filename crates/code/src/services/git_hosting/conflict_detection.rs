//! Contiguous-Hunk Merge Conflict Detection
//!
//! Uses `nostrblue_protocol::code_diff::{parse_unified_diff, check_hunk_conflicts}`
//! to verify every hunk against the target repository's current `HEAD` (trying
//! forge REST APIs first before cloning via `GitService`).
use crate::services::git_hosting::{file_fetcher, git_service};
use crate::utils::nip34::Repository;
use nostrblue_protocol::code_diff::{check_hunk_conflicts, parse_unified_diff};

/// Type of conflict detected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictType {
    /// Expected context/removed lines in a hunk no longer match the target branch.
    ContextMismatch,
    /// The file was deleted from the target branch.
    FileDeleted,
    /// The patch creates a file that already exists on the target branch.
    FileAlreadyExists,
}

/// Information about a detected conflict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictInfo {
    pub file_path: String,
    pub conflict_type: ConflictType,
    pub details: String,
}

async fn read_target_file(repo: &Repository, path: &str, target_ref: &str) -> Result<String, String> {
    let ref_opt = (target_ref != "HEAD" && !target_ref.is_empty()).then_some(target_ref);
    if let Ok(content) = file_fetcher::fetch_file(repo, path, ref_opt).await {
        return Ok(content);
    }
    if !git_service::GitService::is_initialized() {
        git_service::GitService::init().await?;
    }
    git_service()
        .read_file(repo, path, Some(target_ref))
        .await
}

/// Upper bound on files inspected from a single remote patch to prevent
/// unbounded remote fetches on adversarial diffs.
const MAX_CONFLICT_FILES: usize = 200;

fn is_safe_repo_rel_path(path: &str) -> bool {
    !path.is_empty()
        && path != "/dev/null"
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.split('/').any(|seg| seg == ".." || seg == ".")
}

/// Detect potential merge conflicts by comparing the PR's diff against the
/// target repository's current `HEAD` (ignoring stale `parent_commit` arguments
/// unless explicitly passing a branch name).
pub async fn detect_conflicts(repo: &Repository, diff: &str, base_ref: &str) -> Vec<ConflictInfo> {
    let parsed = parse_unified_diff(diff);
    let mut conflicts = Vec::new();

    // Always compare against current HEAD when caller passes a 40-char historical parent SHA
    // so we detect conflicts against the live target branch, not the PR's own ancestor.
    let target_ref = {
        let trimmed = base_ref.trim();
        if trimmed.is_empty()
            || (trimmed.len() == 40 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            "HEAD"
        } else {
            trimmed
        }
    };

    for file in parsed.files.iter().take(MAX_CONFLICT_FILES) {
        let path = file.display_path();
        if !is_safe_repo_rel_path(path) {
            continue;
        }

        if file.is_new {
            if read_target_file(repo, path, target_ref).await.is_ok() {
                conflicts.push(ConflictInfo {
                    file_path: path.to_string(),
                    conflict_type: ConflictType::FileAlreadyExists,
                    details: "Patch creates this file, but it already exists on the target branch"
                        .to_string(),
                });
            }
            continue;
        }

        let current_content = match read_target_file(repo, path, target_ref).await {
            Ok(c) => c,
            Err(_) => {
                if !file.is_deleted {
                    conflicts.push(ConflictInfo {
                        file_path: path.to_string(),
                        conflict_type: ConflictType::FileDeleted,
                        details: "File no longer exists on the target branch".to_string(),
                    });
                }
                continue;
            }
        };

        let hunk_conflicts = check_hunk_conflicts(&current_content, &file.hunks);
        if let Some(first) = hunk_conflicts.first() {
            conflicts.push(ConflictInfo {
                file_path: path.to_string(),
                conflict_type: ConflictType::ContextMismatch,
                details: format!(
                    "Hunk #{} (near line {}) no longer matches target branch: \"{}\"",
                    first.hunk_index.saturating_add(1),
                    first.old_start,
                    first.expected_preview
                ),
            });
        }
    }

    conflicts
}
