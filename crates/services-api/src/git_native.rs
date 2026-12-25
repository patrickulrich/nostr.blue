//! Native git operations using git2 (libgit2).
//!
//! Provides filesystem-based git operations for desktop and mobile platforms.
//! All functions are synchronous and should be called via `tokio::task::spawn_blocking`.

use crate::git_types::{BlameLineEntry, CommitDetailEntry, CommitEntry, FileEntry};
use git2::Repository;
use std::path::Path;

/// Maximum unified diff size returned to UI (2 MiB) to prevent OOM on giant binary/generated diffs.
const MAX_DIFF_BYTES: usize = 2 * 1024 * 1024;

/// Normalize a repository-relative path by stripping leading/trailing slashes.
fn clean_repo_path(path: &str) -> &str {
    path.trim_matches('/')
}

/// Resolve a git ref tolerating bare-repo branch/tag/remote namespaces.
fn resolve_commit<'a>(repo: &'a Repository, git_ref: &str) -> Result<git2::Commit<'a>, String> {
    let trimmed = git_ref.trim();
    let candidates = if trimmed.is_empty() || trimmed == "HEAD" {
        vec![
            "HEAD".to_string(),
            "refs/heads/main".to_string(),
            "refs/heads/master".to_string(),
            "refs/remotes/origin/main".to_string(),
            "refs/remotes/origin/master".to_string(),
        ]
    } else {
        vec![
            trimmed.to_string(),
            format!("refs/heads/{trimmed}"),
            format!("refs/tags/{trimmed}"),
            format!("refs/remotes/origin/{trimmed}"),
        ]
    };

    let mut last_err = None;
    for candidate in candidates {
        match repo
            .revparse_single(&candidate)
            .and_then(|obj| obj.peel_to_commit())
        {
            Ok(commit) => return Ok(commit),
            Err(e) => {
                if last_err.is_none() {
                    last_err = Some(e.to_string());
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| format!("Could not resolve ref '{git_ref}'")))
}

fn format_diff_patch(diff: &git2::Diff<'_>) -> Result<String, String> {
    let mut output = String::new();
    let mut truncated = false;
    let print_res = diff.print(git2::DiffFormat::Patch, |_delta, _hunk, line| {
        if output.len() >= MAX_DIFF_BYTES {
            truncated = true;
            return false;
        }
        let prefix = match line.origin() {
            '+' => "+",
            '-' => "-",
            ' ' => " ",
            _ => "",
        };
        output.push_str(prefix);
        if let Ok(content) = std::str::from_utf8(line.content()) {
            let remaining = MAX_DIFF_BYTES.saturating_sub(output.len());
            if content.len() > remaining {
                let end = content.floor_char_boundary(remaining);
                output.push_str(&content[..end]);
                truncated = true;
                return false;
            }
            output.push_str(content);
        }
        true
    });
    if let Err(e) = print_res
        && !truncated
    {
        return Err(e.to_string());
    }
    if truncated {
        output.push_str("\n\n--- Diff truncated at 2 MiB ---\n");
    }
    Ok(output)
}

/// List files in a directory within a git repository.
pub fn list_files(repo_path: &str, path: &str, git_ref: &str) -> Result<Vec<FileEntry>, String> {
    let repo = Repository::open(repo_path).map_err(|e| e.to_string())?;
    let commit = resolve_commit(&repo, git_ref)?;
    let tree = commit.tree().map_err(|e| e.to_string())?;

    let clean = clean_repo_path(path);
    let subtree = if clean.is_empty() || clean == "." {
        tree
    } else {
        let entry = tree.get_path(Path::new(clean)).map_err(|e| e.to_string())?;
        let obj = entry.to_object(&repo).map_err(|e| e.to_string())?;
        obj.peel_to_tree().map_err(|e| e.to_string())?
    };

    let prefix = if clean.is_empty() || clean == "." {
        String::new()
    } else {
        format!("{clean}/")
    };

    let mut entries = Vec::new();
    for entry in subtree.iter() {
        let name = entry.name().unwrap_or("").to_string();
        let entry_type = match entry.kind() {
            Some(git2::ObjectType::Tree) => "tree",
            _ => "blob",
        };
        entries.push(FileEntry {
            path: format!("{prefix}{name}"),
            name,
            entry_type: entry_type.to_string(),
        });
    }

    // Sort: directories first, then alphabetically
    entries.sort_by(|a, b| {
        let a_is_dir = a.is_directory();
        let b_is_dir = b.is_directory();
        b_is_dir.cmp(&a_is_dir).then(a.name.cmp(&b.name))
    });

    Ok(entries)
}

/// Read a file's raw bytes from the repository (binary-safe).
pub fn read_file_bytes(repo_path: &str, filepath: &str, git_ref: &str) -> Result<Vec<u8>, String> {
    let repo = Repository::open(repo_path).map_err(|e| e.to_string())?;
    let commit = resolve_commit(&repo, git_ref)?;
    let tree = commit.tree().map_err(|e| e.to_string())?;
    let clean = clean_repo_path(filepath);
    let entry = tree.get_path(Path::new(clean)).map_err(|e| e.to_string())?;
    let obj = entry.to_object(&repo).map_err(|e| e.to_string())?;
    if obj.kind() == Some(git2::ObjectType::Tree) {
        return Err(format!("Path '{clean}' is a tree (directory), not a blob"));
    }
    let blob = obj.peel_to_blob().map_err(|e| e.to_string())?;
    Ok(blob.content().to_vec())
}

/// Read a file's content from the repository.
pub fn read_file(repo_path: &str, filepath: &str, git_ref: &str) -> Result<String, String> {
    let bytes = read_file_bytes(repo_path, filepath, git_ref)?;
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

/// Get the list of branches in a repository.
pub fn get_branches(repo_path: &str) -> Result<Vec<String>, String> {
    let repo = Repository::open(repo_path).map_err(|e| e.to_string())?;
    let branches = repo.branches(None).map_err(|e| e.to_string())?;
    let mut names = Vec::new();
    for branch in branches {
        let (branch, _) = branch.map_err(|e| e.to_string())?;
        if let Some(name) = branch.name().map_err(|e| e.to_string())? {
            let short = name.strip_prefix("origin/").unwrap_or(name);
            if short != "HEAD" && !names.iter().any(|n| n == short) {
                names.push(short.to_string());
            }
        }
    }
    Ok(names)
}

/// Get the list of tags in a repository.
pub fn list_tags(repo_path: &str) -> Result<Vec<String>, String> {
    let repo = Repository::open(repo_path).map_err(|e| e.to_string())?;
    let tags = repo.tag_names(None).map_err(|e| e.to_string())?;
    let mut out: Vec<String> = tags
        .iter()
        .flatten()
        .flatten()
        .map(ToString::to_string)
        .collect();
    out.reverse();
    Ok(out)
}

/// Get commit log for a given ref.
pub fn get_log(repo_path: &str, git_ref: &str, count: u32) -> Result<Vec<CommitEntry>, String> {
    let repo = Repository::open(repo_path).map_err(|e| e.to_string())?;
    let commit = resolve_commit(&repo, git_ref)?;
    let mut revwalk = repo.revwalk().map_err(|e| e.to_string())?;
    revwalk.push(commit.id()).map_err(|e| e.to_string())?;
    revwalk
        .set_sorting(git2::Sort::TIME)
        .map_err(|e| e.to_string())?;

    let mut commits = Vec::new();
    for (i, oid) in revwalk.enumerate() {
        if i >= count as usize {
            break;
        }
        let oid = oid.map_err(|e| e.to_string())?;
        let commit = repo.find_commit(oid).map_err(|e| e.to_string())?;
        let author = commit.author();
        commits.push(CommitEntry {
            oid: oid.to_string(),
            message: commit.message().unwrap_or("").to_string(),
            author: author.name().unwrap_or("").to_string(),
            email: author.email().unwrap_or("").to_string(),
            timestamp: commit.time().seconds().max(0) as u64,
            parents: commit.parent_ids().map(|id| id.to_string()).collect(),
        });
    }
    Ok(commits)
}

/// Get a single commit's metadata and unified diff against its first parent (or empty tree for root).
pub fn get_commit_detail(repo_path: &str, sha: &str) -> Result<CommitDetailEntry, String> {
    let repo = Repository::open(repo_path).map_err(|e| e.to_string())?;
    let commit = resolve_commit(&repo, sha)?;
    let commit_tree = commit.tree().map_err(|e| e.to_string())?;
    let parent_tree = match commit.parent(0) {
        Ok(parent) => Some(parent.tree().map_err(|e| e.to_string())?),
        Err(_) => None,
    };
    let diff = repo
        .diff_tree_to_tree(parent_tree.as_ref(), Some(&commit_tree), None)
        .map_err(|e| e.to_string())?;
    let patch = format_diff_patch(&diff)?;
    let author = commit.author();
    Ok(CommitDetailEntry {
        oid: commit.id().to_string(),
        message: commit.message().unwrap_or("").to_string(),
        author: author.name().unwrap_or("").to_string(),
        email: author.email().unwrap_or("").to_string(),
        timestamp: commit.time().seconds().max(0) as u64,
        parents: commit.parent_ids().map(|id| id.to_string()).collect(),
        diff: patch,
    })
}

/// Compute line-by-line git blame for `filepath` at `git_ref`.
pub fn blame_file(
    repo_path: &str,
    filepath: &str,
    git_ref: &str,
) -> Result<Vec<BlameLineEntry>, String> {
    let repo = Repository::open(repo_path).map_err(|e| e.to_string())?;
    let commit = resolve_commit(&repo, git_ref)?;
    let clean = clean_repo_path(filepath);
    let content = read_file(repo_path, clean, git_ref)?;
    let lines: Vec<&str> = content.lines().collect();

    let mut opts = git2::BlameOptions::new();
    opts.newest_commit(commit.id());
    let blame = repo
        .blame_file(Path::new(clean), Some(&mut opts))
        .map_err(|e| e.to_string())?;

    let mut out = Vec::with_capacity(lines.len());
    for (idx, text) in lines.iter().enumerate() {
        let line_no = idx + 1;
        if let Some(hunk) = blame.get_line(line_no) {
            let oid = hunk.final_commit_id();
            let sig = hunk.final_signature();
            let summary = repo
                .find_commit(oid)
                .ok()
                .and_then(|c| c.summary().ok().flatten().map(ToString::to_string))
                .unwrap_or_default();
            out.push(BlameLineEntry {
                line_number: line_no,
                commit_oid: oid.to_string(),
                author: sig
                    .as_ref()
                    .and_then(|s| s.name().ok())
                    .unwrap_or("Unknown")
                    .to_string(),
                email: sig
                    .as_ref()
                    .and_then(|s| s.email().ok())
                    .unwrap_or("")
                    .to_string(),
                timestamp: sig
                    .as_ref()
                    .map(|s| s.when().seconds().max(0) as u64)
                    .unwrap_or(0),
                summary,
                content: (*text).to_string(),
            });
        } else {
            out.push(BlameLineEntry {
                line_number: line_no,
                commit_oid: commit.id().to_string(),
                author: commit.author().name().unwrap_or("Unknown").to_string(),
                email: commit.author().email().unwrap_or("").to_string(),
                timestamp: commit.time().seconds().max(0) as u64,
                summary: commit.summary().ok().flatten().unwrap_or("").to_string(),
                content: (*text).to_string(),
            });
        }
    }
    Ok(out)
}

/// List all file paths recursively (for fuzzy finder).
pub fn list_all_paths(repo_path: &str, git_ref: &str) -> Result<Vec<String>, String> {
    let repo = Repository::open(repo_path).map_err(|e| e.to_string())?;
    let commit = resolve_commit(&repo, git_ref)?;
    let tree = commit.tree().map_err(|e| e.to_string())?;

    let mut paths = Vec::new();
    tree.walk(git2::TreeWalkMode::PreOrder, |root, entry| {
        if entry.kind() == Some(git2::ObjectType::Blob) {
            let name = entry.name().unwrap_or("");
            paths.push(format!("{root}{name}"));
        }
        git2::TreeWalkResult::Ok
    })
    .map_err(|e| e.to_string())?;
    Ok(paths)
}

/// Generate a unified diff between two refs.
pub fn diff_refs(repo_path: &str, base: &str, head: &str) -> Result<String, String> {
    let repo = Repository::open(repo_path).map_err(|e| e.to_string())?;
    let base_tree = resolve_commit(&repo, base)?
        .tree()
        .map_err(|e| e.to_string())?;
    let head_tree = resolve_commit(&repo, head)?
        .tree()
        .map_err(|e| e.to_string())?;

    let diff = repo
        .diff_tree_to_tree(Some(&base_tree), Some(&head_tree), None)
        .map_err(|e| e.to_string())?;

    format_diff_patch(&diff)
}
