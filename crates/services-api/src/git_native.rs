//! Native git operations using git2 (libgit2).
//!
//! Provides filesystem-based git operations for desktop and mobile platforms.
//! All functions are synchronous and should be called via `tokio::task::spawn_blocking`.

use crate::git_types::{BlameLineEntry, CommitDetailEntry, CommitEntry, FileEntry};
use git2::Repository;
use std::path::Path;

/// Maximum unified diff size returned to UI (2 MiB) to prevent OOM on giant binary/generated diffs.
const MAX_DIFF_BYTES: usize = 2 * 1024 * 1024;
/// Maximum single blob size read into memory (10 MiB) to prevent OOM on giant blobs.
pub const MAX_BLOB_BYTES: usize = 10 * 1024 * 1024;
/// Maximum total tree entries walked during directory or recursive path listing.
pub const MAX_TREE_ENTRIES: usize = 50_000;
/// Maximum directory nesting depth during recursive tree walks.
pub const MAX_TREE_DEPTH: usize = 64;
/// Maximum line count processed by `blame_file`.
pub const MAX_BLAME_LINES: usize = 50_000;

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
        if entries.len() >= MAX_TREE_ENTRIES {
            return Err(format!(
                "Directory exceeds maximum entry limit ({MAX_TREE_ENTRIES})"
            ));
        }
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

/// Read a file's raw bytes from the repository (binary-safe), enforcing a hard
/// byte ceiling before copying blob contents into memory.
pub fn read_file_bytes(repo_path: &str, filepath: &str, git_ref: &str) -> Result<Vec<u8>, String> {
    read_file_bytes_with_limit(repo_path, filepath, git_ref, MAX_BLOB_BYTES)
}

fn read_file_bytes_with_limit(
    repo_path: &str,
    filepath: &str,
    git_ref: &str,
    max_blob_bytes: usize,
) -> Result<Vec<u8>, String> {
    let repo = Repository::open(repo_path).map_err(|e| e.to_string())?;
    let commit = resolve_commit(&repo, git_ref)?;
    let tree = commit.tree().map_err(|e| e.to_string())?;
    let clean = clean_repo_path(filepath);
    let entry = tree.get_path(Path::new(clean)).map_err(|e| e.to_string())?;
    if entry.kind() == Some(git2::ObjectType::Tree) {
        return Err(format!("Path '{clean}' is a tree (directory), not a blob"));
    }
    let (obj_size, obj_kind) = repo
        .odb()
        .and_then(|odb| odb.read_header(entry.id()))
        .map_err(|e| e.to_string())?;
    if obj_kind == git2::ObjectType::Tree {
        return Err(format!("Path '{clean}' is a tree (directory), not a blob"));
    }
    if obj_size > max_blob_bytes {
        return Err(format!(
            "File '{clean}' exceeds maximum readable size ({obj_size} > {max_blob_bytes} bytes)"
        ));
    }
    let obj = entry.to_object(&repo).map_err(|e| e.to_string())?;
    if obj.kind() == Some(git2::ObjectType::Tree) {
        return Err(format!("Path '{clean}' is a tree (directory), not a blob"));
    }
    let blob = obj.peel_to_blob().map_err(|e| e.to_string())?;
    if blob.size() > max_blob_bytes {
        return Err(format!(
            "File '{clean}' exceeds maximum readable size ({} > {max_blob_bytes} bytes)",
            blob.size()
        ));
    }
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
    blame_file_with_limit(repo_path, filepath, git_ref, MAX_BLAME_LINES)
}

fn blame_file_with_limit(
    repo_path: &str,
    filepath: &str,
    git_ref: &str,
    max_blame_lines: usize,
) -> Result<Vec<BlameLineEntry>, String> {
    let repo = Repository::open(repo_path).map_err(|e| e.to_string())?;
    let commit = resolve_commit(&repo, git_ref)?;
    let clean = clean_repo_path(filepath);
    let content = read_file(repo_path, clean, git_ref)?;
    let lines: Vec<&str> = content.lines().collect();
    if lines.len() > max_blame_lines {
        return Err(format!(
            "File '{clean}' exceeds maximum blame line limit ({} > {max_blame_lines})",
            lines.len()
        ));
    }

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

/// List all file paths recursively (for fuzzy finder), bounded by entry count
/// and nesting depth to defeat shared-subtree Git tree bombs.
pub fn list_all_paths(repo_path: &str, git_ref: &str) -> Result<Vec<String>, String> {
    list_all_paths_with_limits(repo_path, git_ref, MAX_TREE_ENTRIES, MAX_TREE_DEPTH)
}

fn list_all_paths_with_limits(
    repo_path: &str,
    git_ref: &str,
    max_entries: usize,
    max_depth: usize,
) -> Result<Vec<String>, String> {
    let repo = Repository::open(repo_path).map_err(|e| e.to_string())?;
    let commit = resolve_commit(&repo, git_ref)?;
    let tree = commit.tree().map_err(|e| e.to_string())?;

    let mut paths = Vec::new();
    let mut visited_entries: usize = 0;
    let mut limit_error: Option<String> = None;
    let walk_res = tree.walk(git2::TreeWalkMode::PreOrder, |root, entry| {
        let depth = root.bytes().filter(|&b| b == b'/').count();
        if depth > max_depth {
            limit_error = Some(format!(
                "Repository tree exceeds maximum directory depth ({max_depth})"
            ));
            return git2::TreeWalkResult::Abort;
        }
        visited_entries = visited_entries.saturating_add(1);
        if visited_entries > max_entries {
            limit_error = Some(format!(
                "Repository tree exceeds maximum entry limit ({max_entries})"
            ));
            return git2::TreeWalkResult::Abort;
        }
        match entry.kind() {
            Some(git2::ObjectType::Tree) if depth >= max_depth => {
                limit_error = Some(format!(
                    "Repository tree exceeds maximum directory depth ({max_depth})"
                ));
                return git2::TreeWalkResult::Abort;
            }
            Some(git2::ObjectType::Blob) => {
                let name = entry.name().unwrap_or("");
                paths.push(format!("{root}{name}"));
            }
            _ => {}
        }
        git2::TreeWalkResult::Ok
    });
    if let Some(err) = limit_error {
        return Err(err);
    }
    walk_res.map_err(|e| e.to_string())?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempRepo {
        dir: PathBuf,
    }

    impl TempRepo {
        fn new() -> (Self, Repository) {
            let dir = std::env::temp_dir().join(format!(
                "nostrblue-git-native-test-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&dir).expect("create temp repo dir");
            let repo = Repository::init_bare(&dir).expect("init bare test repo");
            (Self { dir }, repo)
        }

        fn path_str(&self) -> String {
            self.dir.to_string_lossy().to_string()
        }
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn commit_tree(repo: &Repository, tree_oid: git2::Oid, msg: &str) -> git2::Oid {
        let tree = repo.find_tree(tree_oid).expect("find tree");
        let sig = git2::Signature::now("Test", "test@example.com").expect("signature");
        repo.commit(Some("refs/heads/main"), &sig, &sig, msg, &tree, &[])
            .expect("create commit")
    }

    #[test]
    fn read_file_bytes_enforces_blob_size_cap_before_copy() {
        assert_eq!(MAX_BLOB_BYTES, 10 * 1024 * 1024);
        let (tmp, repo) = TempRepo::new();
        let small_oid = repo.blob(b"hello world").expect("small blob");
        let big_oid = repo.blob(&vec![b'x'; 256]).expect("big blob");
        let mut tb = repo.treebuilder(None).expect("treebuilder");
        tb.insert("small.txt", small_oid, 0o100644).unwrap();
        tb.insert("big.bin", big_oid, 0o100644).unwrap();
        let tree_oid = tb.write().unwrap();
        commit_tree(&repo, tree_oid, "initial");
        let path = tmp.path_str();

        let small = read_file_bytes_with_limit(&path, "small.txt", "main", 64).unwrap();
        assert_eq!(small, b"hello world");

        let err = read_file_bytes_with_limit(&path, "big.bin", "main", 64).unwrap_err();
        assert!(
            err.contains("exceeds maximum readable size"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn blame_file_enforces_line_limit() {
        assert_eq!(MAX_BLAME_LINES, 50_000);
        let (tmp, repo) = TempRepo::new();
        let content = (0..20)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let blob_oid = repo.blob(content.as_bytes()).expect("blob");
        let mut tb = repo.treebuilder(None).expect("treebuilder");
        tb.insert("lines.txt", blob_oid, 0o100644).unwrap();
        let tree_oid = tb.write().unwrap();
        commit_tree(&repo, tree_oid, "add lines");
        let path = tmp.path_str();

        let ok = blame_file_with_limit(&path, "lines.txt", "main", 25).unwrap();
        assert_eq!(ok.len(), 20);

        let err = blame_file_with_limit(&path, "lines.txt", "main", 10).unwrap_err();
        assert!(
            err.contains("maximum blame line limit"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn list_all_paths_blocks_shared_subtree_tree_bomb_and_excessive_depth() {
        assert_eq!(MAX_TREE_ENTRIES, 50_000);
        assert_eq!(MAX_TREE_DEPTH, 64);

        // 1. Shared-subtree DAG tree bomb (2^12 = 4,096 virtual leaf paths from 13 objects).
        let (tmp_bomb, repo_bomb) = TempRepo::new();
        let leaf = repo_bomb.blob(b"leaf").expect("leaf blob");
        let mut current_tree = {
            let mut tb = repo_bomb.treebuilder(None).unwrap();
            tb.insert("f", leaf, 0o100644).unwrap();
            tb.write().unwrap()
        };
        for _ in 0..12 {
            let mut tb = repo_bomb.treebuilder(None).unwrap();
            tb.insert("a", current_tree, 0o040000).unwrap();
            tb.insert("b", current_tree, 0o040000).unwrap();
            current_tree = tb.write().unwrap();
        }
        commit_tree(&repo_bomb, current_tree, "tree bomb");
        let bomb_path = tmp_bomb.path_str();

        let err = list_all_paths_with_limits(&bomb_path, "main", 100, 64).unwrap_err();
        assert!(
            err.contains("maximum entry limit"),
            "tree bomb should hit entry limit: {err}"
        );

        // 2. Deeply nested single chain exceeding max_depth.
        let (tmp_deep, repo_deep) = TempRepo::new();
        let leaf = repo_deep.blob(b"deep").unwrap();
        let mut deep_tree = {
            let mut tb = repo_deep.treebuilder(None).unwrap();
            tb.insert("file.txt", leaf, 0o100644).unwrap();
            tb.write().unwrap()
        };
        for lvl in 0..5 {
            let mut tb = repo_deep.treebuilder(None).unwrap();
            tb.insert(format!("d{lvl}"), deep_tree, 0o040000).unwrap();
            deep_tree = tb.write().unwrap();
        }
        commit_tree(&repo_deep, deep_tree, "deep tree");
        let deep_path = tmp_deep.path_str();

        let err = list_all_paths_with_limits(&deep_path, "main", 1_000, 3).unwrap_err();
        assert!(
            err.contains("maximum directory depth"),
            "deep tree should hit depth limit: {err}"
        );
        let ok = list_all_paths_with_limits(&deep_path, "main", 1_000, 6).unwrap();
        assert_eq!(ok, vec!["d4/d3/d2/d1/d0/file.txt".to_string()]);
    }
}
