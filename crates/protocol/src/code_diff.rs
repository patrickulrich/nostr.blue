//! Pure-Rust, zero-dependency Myers/LCS diff generator, strict unified diff /
//! `git format-patch` parser, and contiguous-hunk conflict detector.
//!
//! Shared across `/code` file editing (`file_form.rs`), PR/commit diff viewing
//! (`diff_viewer.rs`), and merge conflict detection (`conflict_detection.rs`).

/// Kind of line inside a parsed diff hunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLineKind {
    Context,
    Add,
    Remove,
    Info,
}

/// One line inside a parsed diff hunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedDiffLine {
    pub kind: DiffLineKind,
    pub old_num: Option<usize>,
    pub new_num: Option<usize>,
    pub content: String,
}

/// One hunk (`@@ -old_start,old_count +new_start,new_count @@ ...`) in a diff file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedDiffHunk {
    pub header: String,
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub lines: Vec<ParsedDiffLine>,
}

/// One file section inside a parsed unified diff / patch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedDiffFile {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub is_new: bool,
    pub is_deleted: bool,
    pub is_binary: bool,
    pub hunks: Vec<ParsedDiffHunk>,
    pub additions: usize,
    pub deletions: usize,
}

impl ParsedDiffFile {
    /// Preferred display/lookup path (`new_path` unless deleted, in which case `old_path`).
    pub fn display_path(&self) -> &str {
        if self.is_deleted {
            self.old_path
                .as_deref()
                .or(self.new_path.as_deref())
                .unwrap_or("")
        } else {
            self.new_path
                .as_deref()
                .or(self.old_path.as_deref())
                .unwrap_or("")
        }
    }
}

/// Complete result of parsing a unified diff or `git format-patch` email.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedDiff {
    /// Leading commit message / email preamble before the first diff header, if any.
    pub preamble: String,
    pub files: Vec<ParsedDiffFile>,
    pub total_additions: usize,
    pub total_deletions: usize,
}

/// Result of checking a file's hunks against current target-branch content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HunkConflict {
    pub hunk_index: usize,
    pub old_start: usize,
    pub expected_preview: String,
}

/// Check if a string contains a unified diff (git-style OR plain `---`/`+++` + `@@`).
pub fn is_unified_diff(content: &str) -> bool {
    let mut saw_minus = false;
    let mut saw_plus = false;
    for line in content.lines() {
        if line.starts_with("diff --git ") {
            return true;
        }
        if line.starts_with("--- ") {
            saw_minus = true;
        } else if saw_minus && line.starts_with("+++ ") {
            saw_plus = true;
        } else if saw_plus && line.starts_with("@@ -") {
            return true;
        }
    }
    false
}

/// Format a path for git diff headers, quoting if it contains spaces, quotes, or control chars.
pub fn format_git_path(prefix: &str, path: &str) -> String {
    let needs_quote = path
        .chars()
        .any(|c| c == '"' || c == '\\' || c == '\t' || c.is_control() || c == ' ');
    if !needs_quote {
        return format!("{prefix}{path}");
    }
    let mut escaped = String::with_capacity(prefix.len() + path.len() + 4);
    escaped.push('"');
    escaped.push_str(prefix);
    for ch in path.chars() {
        match ch {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\t' => escaped.push_str("\\t"),
            other => escaped.push(other),
        }
    }
    escaped.push('"');
    escaped
}

/// Unquote a git C-escaped diff path token (including octal escapes `\NNN`) and strip `a/` or `b/`.
fn unquote_git_path(raw: &str) -> String {
    let trimmed = raw.trim();
    // Strip trailing tab timestamp from plain unified diffs (`--- a/foo\t2026-01-01`)
    let no_ts = trimmed.split('\t').next().unwrap_or(trimmed).trim();
    let unquoted = if no_ts.starts_with('"') && no_ts.ends_with('"') && no_ts.len() >= 2 {
        let inner = &no_ts[1..no_ts.len() - 1];
        let mut bytes = Vec::with_capacity(inner.len());
        let mut chars = inner.as_bytes().iter().copied().peekable();
        while let Some(b) = chars.next() {
            if b == b'\\' {
                match chars.next() {
                    Some(b'n') => bytes.push(b'\n'),
                    Some(b't') => bytes.push(b'\t'),
                    Some(b'r') => bytes.push(b'\r'),
                    Some(b'"') => bytes.push(b'"'),
                    Some(b'\\') => bytes.push(b'\\'),
                    Some(d1 @ b'0'..=b'7') => {
                        let mut val = (d1 - b'0') as u16;
                        for _ in 0..2 {
                            if let Some(&d) = chars.peek()
                                && (b'0'..=b'7').contains(&d)
                            {
                                val = val * 8 + (d - b'0') as u16;
                                chars.next();
                            }
                        }
                        bytes.push((val & 0xff) as u8);
                    }
                    Some(other) => bytes.push(other),
                    None => break,
                }
            } else {
                bytes.push(b);
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        no_ts.to_string()
    };

    if unquoted == "/dev/null" {
        return unquoted;
    }
    unquoted
        .strip_prefix("a/")
        .or_else(|| unquoted.strip_prefix("b/"))
        .unwrap_or(&unquoted)
        .to_string()
}

/// Extract `(old_path, new_path)` from a `diff --git ...` header line.
fn parse_diff_git_header(line: &str) -> (Option<String>, Option<String>) {
    let Some(rest) = line.strip_prefix("diff --git ") else {
        return (None, None);
    };
    // Parse two space-separated tokens, respecting double-quoted strings.
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut escape = false;
    for ch in rest.chars() {
        if escape {
            cur.push(ch);
            escape = false;
            continue;
        }
        if ch == '\\' && in_quote {
            cur.push(ch);
            escape = true;
            continue;
        }
        if ch == '"' {
            in_quote = !in_quote;
            cur.push(ch);
            continue;
        }
        if ch == ' ' && !in_quote {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    if tokens.len() == 2 {
        return (
            Some(unquote_git_path(&tokens[0])),
            Some(unquote_git_path(&tokens[1])),
        );
    }
    // Unquoted paths containing spaces (e.g. `diff --git a/my file.txt b/my file.txt`)
    if let Some((left, right)) = rest.split_once(" b/") {
        return (
            Some(unquote_git_path(left)),
            Some(unquote_git_path(&format!("b/{right}"))),
        );
    }
    (None, None)
}

/// Parse `@@ -old_start[,old_count] +new_start[,new_count] @@ ...`.
fn parse_hunk_header(line: &str) -> Option<(usize, usize, usize, usize)> {
    let rest = line.strip_prefix("@@ ")?;
    let end_markers = rest.find(" @@")?;
    let range_spec = rest.get(..end_markers)?;
    let mut parts = range_spec.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;

    let parse_pair = |spec: &str| -> Option<(usize, usize)> {
        if let Some((s, c)) = spec.split_once(',') {
            Some((s.parse().ok()?, c.parse().ok()?))
        } else {
            Some((spec.parse().ok()?, 1))
        }
    };

    let (old_start, old_count) = parse_pair(old_part)?;
    let (new_start, new_count) = parse_pair(new_part)?;
    Some((old_start, old_count, new_start, new_count))
}

/// Parse a git diff, `git format-patch` email, or plain unified diff (`---`/`+++`)
/// with strict hunk line counting so `git format-patch` trailers (`-- \n2.45.0`)
/// and multi-patch commit messages never corrupt line numbers.
pub fn parse_unified_diff(input: &str) -> ParsedDiff {
    let mut result = ParsedDiff::default();
    let mut preamble_lines: Vec<&str> = Vec::new();
    let mut saw_any_file = false;

    let mut current_file: Option<ParsedDiffFile> = None;
    let mut current_hunk: Option<ParsedDiffHunk> = None;
    let mut old_remaining: usize = 0;
    let mut new_remaining: usize = 0;
    let mut old_line: usize = 0;
    let mut new_line: usize = 0;
    let mut in_hunk = false;

    let flush_hunk = |file: &mut Option<ParsedDiffFile>, hunk: &mut Option<ParsedDiffHunk>| {
        if let (Some(f), Some(h)) = (file.as_mut(), hunk.take()) {
            f.hunks.push(h);
        }
    };

    let flush_file = |res: &mut ParsedDiff,
                      file: &mut Option<ParsedDiffFile>,
                      hunk: &mut Option<ParsedDiffHunk>| {
        flush_hunk(file, hunk);
        if let Some(f) = file.take() {
            res.total_additions = res.total_additions.saturating_add(f.additions);
            res.total_deletions = res.total_deletions.saturating_add(f.deletions);
            res.files.push(f);
        }
    };

    let lines: Vec<&str> = input.lines().collect();
    let mut idx = 0;
    while idx < lines.len() {
        let line = lines[idx];

        // Inside a hunk, consume strictly up to old_remaining / new_remaining
        if in_hunk {
            if line.starts_with("\\ No newline at end of file") {
                if let Some(h) = current_hunk.as_mut() {
                    h.lines.push(ParsedDiffLine {
                        kind: DiffLineKind::Info,
                        old_num: None,
                        new_num: None,
                        content: line.to_string(),
                    });
                }
                idx += 1;
                continue;
            }
            if old_remaining > 0 || new_remaining > 0 {
                if let Some(rest) = line.strip_prefix('+')
                    && new_remaining > 0
                {
                    if let Some(h) = current_hunk.as_mut() {
                        h.lines.push(ParsedDiffLine {
                            kind: DiffLineKind::Add,
                            old_num: None,
                            new_num: Some(new_line),
                            content: rest.to_string(),
                        });
                    }
                    if let Some(f) = current_file.as_mut() {
                        f.additions = f.additions.saturating_add(1);
                    }
                    new_line = new_line.saturating_add(1);
                    new_remaining -= 1;
                    idx += 1;
                    continue;
                }
                if let Some(rest) = line.strip_prefix('-')
                    && old_remaining > 0
                {
                    if let Some(h) = current_hunk.as_mut() {
                        h.lines.push(ParsedDiffLine {
                            kind: DiffLineKind::Remove,
                            old_num: Some(old_line),
                            new_num: None,
                            content: rest.to_string(),
                        });
                    }
                    if let Some(f) = current_file.as_mut() {
                        f.deletions = f.deletions.saturating_add(1);
                    }
                    old_line = old_line.saturating_add(1);
                    old_remaining -= 1;
                    idx += 1;
                    continue;
                }
                if (line.starts_with(' ') || line.is_empty())
                    && old_remaining > 0
                    && new_remaining > 0
                {
                    let content = line.strip_prefix(' ').unwrap_or("");
                    if let Some(h) = current_hunk.as_mut() {
                        h.lines.push(ParsedDiffLine {
                            kind: DiffLineKind::Context,
                            old_num: Some(old_line),
                            new_num: Some(new_line),
                            content: content.to_string(),
                        });
                    }
                    old_line = old_line.saturating_add(1);
                    new_line = new_line.saturating_add(1);
                    old_remaining -= 1;
                    new_remaining -= 1;
                    idx += 1;
                    continue;
                }
            }
            // Hunk finished (counts reached 0 or unexpected header boundary)
            flush_hunk(&mut current_file, &mut current_hunk);
            in_hunk = false;
            // Re-process current line outside hunk
        }

        // `git format-patch` signature trailer (`-- ` followed by git version)
        if line == "-- " && saw_any_file {
            flush_file(&mut result, &mut current_file, &mut current_hunk);
            break;
        }

        // New git file section
        if line.starts_with("diff --git ") {
            flush_file(&mut result, &mut current_file, &mut current_hunk);
            saw_any_file = true;
            let (old_p, new_p) = parse_diff_git_header(line);
            current_file = Some(ParsedDiffFile {
                old_path: old_p,
                new_path: new_p,
                is_new: false,
                is_deleted: false,
                is_binary: false,
                hunks: Vec::new(),
                additions: 0,
                deletions: 0,
            });
            idx += 1;
            continue;
        }

        // Plain unified diff file boundary: `--- <old>` followed by `+++ <new>`
        if let Some(raw_old) = line.strip_prefix("--- ")
            && idx + 1 < lines.len()
            && let Some(raw_new) = lines[idx + 1].strip_prefix("+++ ")
        {
            // If we don't have an open file yet (plain diff without `diff --git`) or
            // the open file already has hunks, start a fresh file entry.
            let need_new_file = current_file
                .as_ref()
                .map(|f| !f.hunks.is_empty())
                .unwrap_or(true);
            if need_new_file {
                flush_file(&mut result, &mut current_file, &mut current_hunk);
                saw_any_file = true;
                current_file = Some(ParsedDiffFile {
                    old_path: None,
                    new_path: None,
                    is_new: false,
                    is_deleted: false,
                    is_binary: false,
                    hunks: Vec::new(),
                    additions: 0,
                    deletions: 0,
                });
            }
            if let Some(f) = current_file.as_mut() {
                let old_p = unquote_git_path(raw_old);
                let new_p = unquote_git_path(raw_new);
                if old_p == "/dev/null" {
                    f.is_new = true;
                } else {
                    f.old_path = Some(old_p);
                }
                if new_p == "/dev/null" {
                    f.is_deleted = true;
                } else {
                    f.new_path = Some(new_p);
                }
            }
            idx += 2;
            continue;
        }

        // File metadata lines inside a file header
        if let Some(f) = current_file.as_mut() {
            if line.starts_with("new file mode ") {
                f.is_new = true;
                idx += 1;
                continue;
            }
            if line.starts_with("deleted file mode ") {
                f.is_deleted = true;
                idx += 1;
                continue;
            }
            if let Some(from) = line.strip_prefix("rename from ") {
                f.old_path = Some(unquote_git_path(from));
                idx += 1;
                continue;
            }
            if let Some(to) = line.strip_prefix("rename to ") {
                f.new_path = Some(unquote_git_path(to));
                idx += 1;
                continue;
            }
            if line.starts_with("Binary files ") || line == "GIT binary patch" {
                f.is_binary = true;
                idx += 1;
                continue;
            }
            if line.starts_with("@@ ")
                && let Some((os, oc, ns, nc)) = parse_hunk_header(line)
            {
                flush_hunk(&mut current_file, &mut current_hunk);
                current_hunk = Some(ParsedDiffHunk {
                    header: line.to_string(),
                    old_start: os,
                    old_count: oc,
                    new_start: ns,
                    new_count: nc,
                    lines: Vec::new(),
                });
                old_line = os;
                new_line = ns;
                old_remaining = oc;
                new_remaining = nc;
                in_hunk = true;
                idx += 1;
                continue;
            }
        }

        if !saw_any_file {
            preamble_lines.push(line);
        }
        idx += 1;
    }

    flush_file(&mut result, &mut current_file, &mut current_hunk);
    result.preamble = preamble_lines.join("\n").trim().to_string();
    result
}

/// Edit operation for line-level diffing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditOp {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

/// Split text into lines preserving trailing-newline knowledge.
fn split_diff_lines(text: &str) -> (Vec<&str>, bool) {
    if text.is_empty() {
        return (Vec::new(), true);
    }
    let has_trailing_nl = text.ends_with('\n');
    let lines: Vec<&str> = text.lines().collect();
    (lines, has_trailing_nl)
}

/// Maximum Myers edit distance before falling back to replace-all.
///
/// With triangular band storage (`2 * d + 1` entries at step `d`), `512` caps
/// trace memory at `(513^2) * size_of::<usize>()` (~1 MiB on wasm32, ~2 MiB on
/// 64-bit) instead of 134–268 MiB.
const MAX_MYERS_EDITS: usize = 512;

/// Maximum combined non-matching line count (`mn + mm`) before bypassing the
/// Myers grid directly in favor of the linear replace-all fallback.
const MAX_MYERS_INPUT_LINES: usize = 20_000;

/// Compute a minimal edit script between `old` and `new` lines using Myers' O(ND) algorithm
/// (with strict memory and input-size bounds so WASM never OOMs or stalls on
/// massive generated or adversarial files).
fn myers_diff(old: &[&str], new: &[&str]) -> Vec<EditOp> {
    let n = old.len();
    let m = new.len();
    if n == 0 && m == 0 {
        return Vec::new();
    }
    if n == 0 {
        return (0..m).map(EditOp::Insert).collect();
    }
    if m == 0 {
        return (0..n).map(EditOp::Delete).collect();
    }

    // Strip common prefix and suffix to keep the DP grid small in common edit cases.
    let mut prefix = 0;
    while prefix < n && prefix < m && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < (n - prefix)
        && suffix < (m - prefix)
        && old[n - 1 - suffix] == new[m - 1 - suffix]
    {
        suffix += 1;
    }

    let mid_old = &old[prefix..n - suffix];
    let mid_new = &new[prefix..m - suffix];
    let mn = mid_old.len();
    let mm = mid_new.len();

    let mut ops = Vec::with_capacity(n.saturating_add(m));
    for idx in 0..prefix {
        ops.push(EditOp::Equal(idx, idx));
    }

    if mn == 0 {
        for j in 0..mm {
            ops.push(EditOp::Insert(prefix + j));
        }
    } else if mm == 0 {
        for i in 0..mn {
            ops.push(EditOp::Delete(prefix + i));
        }
    } else if mn.saturating_add(mm) > MAX_MYERS_INPUT_LINES {
        for i in 0..mn {
            ops.push(EditOp::Delete(prefix + i));
        }
        for j in 0..mm {
            ops.push(EditOp::Insert(prefix + j));
        }
    } else {
        let max_d = mn.saturating_add(mm).min(MAX_MYERS_EDITS);
        let offset = max_d as isize;
        let width = 2 * max_d + 1;
        let mut v = vec![0usize; width];
        let mut trace: Vec<Vec<usize>> = Vec::new();
        let mut found_d: Option<usize> = None;

        'outer: for d in 0..=max_d {
            // Store only the active `[-d..=+d]` diagonal band to keep peak
            // memory triangular (`~1 MiB` on wasm32 / `~2 MiB` on 64-bit).
            trace.push(v[max_d - d..=max_d + d].to_vec());
            let d_i = d as isize;
            let mut k = -d_i;
            while k <= d_i {
                let k_idx = (k + offset) as usize;
                let mut x = if k == -d_i || (k != d_i && v[k_idx - 1] < v[k_idx + 1]) {
                    v[k_idx + 1]
                } else {
                    v[k_idx - 1].saturating_add(1)
                };
                let Some(mut y) = (x as isize).checked_sub(k).and_then(|val| usize::try_from(val).ok()) else {
                    break 'outer;
                };
                while x < mn && y < mm && mid_old[x] == mid_new[y] {
                    x += 1;
                    y += 1;
                }
                v[k_idx] = x;
                if x >= mn && y >= mm {
                    found_d = Some(d);
                    break 'outer;
                }
                k += 2;
            }
        }

        if let Some(d_final) = found_d {
            let mut mid_ops = Vec::new();
            let mut x = mn;
            let mut y = mm;
            let mut backtrack_ok = true;
            for d in (1..=d_final).rev() {
                let Some(prev_v) = trace.get(d) else {
                    backtrack_ok = false;
                    break;
                };
                let d_i = d as isize;
                let k = x as isize - y as isize;
                let Some(k_idx) = k.checked_add(d_i).and_then(|val| usize::try_from(val).ok()) else {
                    backtrack_ok = false;
                    break;
                };
                let prev_k = if k == -d_i
                    || (k != d_i
                        && prev_v.get(k_idx.saturating_sub(1)).copied().unwrap_or(0)
                            < prev_v.get(k_idx + 1).copied().unwrap_or(0))
                {
                    k + 1
                } else {
                    k - 1
                };
                let Some(prev_k_idx) = prev_k
                    .checked_add(d_i)
                    .and_then(|val| usize::try_from(val).ok())
                else {
                    backtrack_ok = false;
                    break;
                };
                let Some(&prev_x) = prev_v.get(prev_k_idx) else {
                    backtrack_ok = false;
                    break;
                };
                let Some(prev_y) = (prev_x as isize)
                    .checked_sub(prev_k)
                    .and_then(|val| usize::try_from(val).ok())
                else {
                    backtrack_ok = false;
                    break;
                };

                while x > prev_x && y > prev_y {
                    x -= 1;
                    y -= 1;
                    mid_ops.push(EditOp::Equal(prefix + x, prefix + y));
                }
                if x == prev_x {
                    if y == 0 {
                        backtrack_ok = false;
                        break;
                    }
                    y -= 1;
                    mid_ops.push(EditOp::Insert(prefix + y));
                } else {
                    if x == 0 {
                        backtrack_ok = false;
                        break;
                    }
                    x -= 1;
                    mid_ops.push(EditOp::Delete(prefix + x));
                }
            }
            if backtrack_ok {
                while x > 0 && y > 0 {
                    x -= 1;
                    y -= 1;
                    mid_ops.push(EditOp::Equal(prefix + x, prefix + y));
                }
                mid_ops.reverse();
                ops.extend(mid_ops);
            } else {
                for i in 0..mn {
                    ops.push(EditOp::Delete(prefix + i));
                }
                for j in 0..mm {
                    ops.push(EditOp::Insert(prefix + j));
                }
            }
        } else {
            // Bounded fallback for gigantic un-alignable files
            for i in 0..mn {
                ops.push(EditOp::Delete(prefix + i));
            }
            for j in 0..mm {
                ops.push(EditOp::Insert(prefix + j));
            }
        }
    }

    for s in 0..suffix {
        ops.push(EditOp::Equal(n - suffix + s, m - suffix + s));
    }

    ops
}

/// Generate a minimal unified diff (`diff --git ...`) between `old_text` and `new_text`
/// with `context_lines` (typically 3) around each change.
pub fn generate_unified_diff(
    path: &str,
    old_text: &str,
    new_text: &str,
    context_lines: usize,
) -> String {
    let (old_lines, old_nl) = split_diff_lines(old_text);
    let (new_lines, new_nl) = split_diff_lines(new_text);

    let a_path = format_git_path("a/", path);
    let b_path = format_git_path("b/", path);

    let ops = myers_diff(&old_lines, &new_lines);
    let change_indices: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter_map(|(idx, op)| (!matches!(op, EditOp::Equal(_, _))).then_some(idx))
        .collect();

    if change_indices.is_empty() && old_nl == new_nl {
        return String::new();
    }

    // Group changes whose context windows overlap into contiguous hunk ranges over `ops`.
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    if change_indices.is_empty() {
        // Only trailing newline changed: emit a hunk covering the final line.
        let last = ops.len().saturating_sub(1);
        let start = last.saturating_sub(context_lines);
        ranges.push((start, ops.len()));
    } else {
        let mut cur_start = change_indices[0].saturating_sub(context_lines);
        let mut cur_end = change_indices[0]
            .saturating_add(context_lines)
            .saturating_add(1)
            .min(ops.len());
        for &ci in &change_indices[1..] {
            let next_start = ci.saturating_sub(context_lines);
            let next_end = ci
                .saturating_add(context_lines)
                .saturating_add(1)
                .min(ops.len());
            if next_start <= cur_end {
                cur_end = cur_end.max(next_end);
            } else {
                ranges.push((cur_start, cur_end));
                cur_start = next_start;
                cur_end = next_end;
            }
        }
        ranges.push((cur_start, cur_end));
    }

    let mut out = String::new();
    out.push_str(&format!("diff --git {a_path} {b_path}\n"));
    out.push_str(&format!("--- {a_path}\n"));
    out.push_str(&format!("+++ {b_path}\n"));

    for (start, end) in ranges {
        let Some(slice) = ops.get(start..end) else {
            continue;
        };
        let mut old_start = None;
        let mut new_start = None;
        let mut old_count = 0usize;
        let mut new_count = 0usize;

        // Track coordinates before `start` in case a hunk is insert-only or delete-only.
        let mut pre_old = 0usize;
        let mut pre_new = 0usize;
        for op in ops.get(..start).unwrap_or(&[]) {
            match op {
                EditOp::Equal(_, _) => {
                    pre_old += 1;
                    pre_new += 1;
                }
                EditOp::Delete(_) => pre_old += 1,
                EditOp::Insert(_) => pre_new += 1,
            }
        }

        for op in slice {
            match *op {
                EditOp::Equal(oi, ni) => {
                    old_start.get_or_insert(oi + 1);
                    new_start.get_or_insert(ni + 1);
                    old_count += 1;
                    new_count += 1;
                }
                EditOp::Delete(oi) => {
                    old_start.get_or_insert(oi + 1);
                    old_count += 1;
                }
                EditOp::Insert(ni) => {
                    new_start.get_or_insert(ni + 1);
                    new_count += 1;
                }
            }
        }

        let os = old_start.unwrap_or(pre_old);
        let ns = new_start.unwrap_or(pre_new);
        out.push_str(&format!("@@ -{os},{old_count} +{ns},{new_count} @@\n"));

        for op in slice {
            match *op {
                EditOp::Equal(oi, ni) => {
                    out.push(' ');
                    out.push_str(old_lines[oi]);
                    out.push('\n');
                    if oi + 1 == old_lines.len() && !old_nl && ni + 1 == new_lines.len() && !new_nl
                    {
                        out.push_str("\\ No newline at end of file\n");
                    }
                }
                EditOp::Delete(oi) => {
                    out.push('-');
                    out.push_str(old_lines[oi]);
                    out.push('\n');
                    if oi + 1 == old_lines.len() && !old_nl {
                        out.push_str("\\ No newline at end of file\n");
                    }
                }
                EditOp::Insert(ni) => {
                    out.push('+');
                    out.push_str(new_lines[ni]);
                    out.push('\n');
                    if ni + 1 == new_lines.len() && !new_nl {
                        out.push_str("\\ No newline at end of file\n");
                    }
                }
            }
        }
    }

    out
}

/// Generate a unified diff for a newly created file (`--- /dev/null`).
pub fn generate_new_file_diff(path: &str, content: &str) -> String {
    let (lines, has_nl) = split_diff_lines(content);
    let a_path = format_git_path("a/", path);
    let b_path = format_git_path("b/", path);
    let mut out = String::new();
    out.push_str(&format!("diff --git {a_path} {b_path}\n"));
    out.push_str("new file mode 100644\n");
    out.push_str("--- /dev/null\n");
    out.push_str(&format!("+++ {b_path}\n"));
    if lines.is_empty() {
        out.push_str("@@ -0,0 +0,0 @@\n");
    } else {
        out.push_str(&format!("@@ -0,0 +1,{} @@\n", lines.len()));
        for (i, line) in lines.iter().enumerate() {
            out.push('+');
            out.push_str(line);
            out.push('\n');
            if i + 1 == lines.len() && !has_nl {
                out.push_str("\\ No newline at end of file\n");
            }
        }
    }
    out
}

/// Verify whether every hunk in `hunks` can apply cleanly against `base_content`
/// using contiguous line-sequence matching (tolerating line-offset drift cleanly
/// while detecting modified/reordered/missing context lines).
pub fn check_hunk_conflicts(base_content: &str, hunks: &[ParsedDiffHunk]) -> Vec<HunkConflict> {
    let base_lines: Vec<&str> = base_content.lines().collect();
    let mut conflicts = Vec::new();

    for (hunk_index, hunk) in hunks.iter().enumerate() {
        let expected: Vec<&str> = hunk
            .lines
            .iter()
            .filter(|l| matches!(l.kind, DiffLineKind::Context | DiffLineKind::Remove))
            .map(|l| l.content.as_str())
            .collect();

        if expected.is_empty() {
            continue;
        }

        // First try exact contiguous match near `old_start`, then anywhere in file.
        let found = find_contiguous_match(&base_lines, &expected, hunk.old_start);
        if !found {
            let preview = expected
                .iter()
                .find(|l| !l.trim().is_empty())
                .copied()
                .unwrap_or(expected[0]);
            let truncated = if preview.len() > 64 {
                let end = preview.floor_char_boundary(64);
                format!("{}...", &preview[..end])
            } else {
                preview.to_string()
            };
            conflicts.push(HunkConflict {
                hunk_index,
                old_start: hunk.old_start,
                expected_preview: truncated,
            });
        }
    }

    conflicts
}

fn find_contiguous_match(base: &[&str], expected: &[&str], hint_one_based: usize) -> bool {
    if expected.is_empty() {
        return true;
    }
    if expected.len() > base.len() {
        return false;
    }
    let hint_idx = hint_one_based.saturating_sub(1);
    if let Some(hint_end) = hint_idx.checked_add(expected.len())
        && base.get(hint_idx..hint_end) == Some(expected)
    {
        return true;
    }
    // Allow shifted offsets when earlier lines changed, requiring exact contiguous match.
    base.windows(expected.len()).any(|win| win == expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn myers_diff_produces_minimal_context_hunks() {
        let old = "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n";
        let new = "l1\nl2\nl3\nl4\nl5-edit\nl6\nl7\nl8\nl9\nl10\n";
        let diff = generate_unified_diff("src/lib.rs", old, new, 2);
        assert!(diff.contains("@@ -3,5 +3,5 @@"), "got:\n{diff}");
        assert!(diff.contains(" l3\n l4\n-l5\n+l5-edit\n l6\n l7\n"), "got:\n{diff}");
        assert!(!diff.contains("-l1\n"), "unchanged lines should not be deleted");
    }

    #[test]
    fn roundtrip_parse_format_patch_ignores_preamble_and_trailer() {
        let patch = concat!(
            "From 1234567890abcdef Mon Sep 17 00:00:00 2001\n",
            "From: Alice <alice@example.com>\n",
            "Date: Sun, 21 Dec 2026 12:00:00 +0000\n",
            "Subject: [PATCH] Fix greeting\n",
            "\n",
            "Detailed explanation.\n",
            "---\n",
            " src/main.rs | 2 +-\n",
            " 1 file changed, 1 insertion(+), 1 deletion(-)\n",
            "\n",
            "diff --git a/src/main.rs b/src/main.rs\n",
            "index 1111111..2222222 100644\n",
            "--- a/src/main.rs\n",
            "+++ b/src/main.rs\n",
            "@@ -1,3 +1,3 @@\n",
            " fn main() {\n",
            "-    println!(\"old\");\n",
            "+    println!(\"new\");\n",
            " }\n",
            "-- \n",
            "2.45.0\n",
        );
        let parsed = parse_unified_diff(patch);
        assert!(parsed.preamble.contains("Fix greeting"));
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.files[0].display_path(), "src/main.rs");
        assert_eq!(parsed.total_additions, 1);
        assert_eq!(parsed.total_deletions, 1);
        assert_eq!(parsed.files[0].hunks[0].lines.len(), 4);
    }

    #[test]
    fn parses_plain_unified_diff_and_quoted_paths() {
        let plain = "--- \"a/dir with spaces/file.txt\"\t2026-01-01\n+++ \"b/dir with spaces/file.txt\"\t2026-01-02\n@@ -1,1 +1,1 @@\n-hello\n+world\n";
        assert!(is_unified_diff(plain));
        let parsed = parse_unified_diff(plain);
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.files[0].display_path(), "dir with spaces/file.txt");
        assert_eq!(parsed.total_additions, 1);
        assert_eq!(parsed.total_deletions, 1);
    }

    #[test]
    fn check_hunk_conflicts_detects_modified_context_and_allows_offset_shift() {
        let diff = generate_unified_diff("a.rs", "a\nb\nc\nd\n", "a\nb\nX\nd\n", 1);
        let parsed = parse_unified_diff(&diff);
        let hunks = &parsed.files[0].hunks;
        // Exact base applies cleanly
        assert!(check_hunk_conflicts("a\nb\nc\nd\n", hunks).is_empty());
        // Shifted base still has contiguous `b\nc\nd`
        assert!(check_hunk_conflicts("header\na\nb\nc\nd\n", hunks).is_empty());
        // Modified middle line conflicts even though first line `b` still exists!
        let conflicts = check_hunk_conflicts("a\nb\nDIFFERENT\nd\n", hunks);
        assert_eq!(conflicts.len(), 1);
    }

    #[test]
    fn wraparound_hunk_hints_never_panic_in_parser_or_conflict_checker() {
        let max_u = usize::MAX;
        let crafted = format!(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -{max_u},3 +{max_u},3 @@\n line1\n-line2\n+line2_new\n line3\n"
        );
        let parsed = parse_unified_diff(&crafted);
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.files[0].hunks.len(), 1);
        assert_eq!(parsed.files[0].hunks[0].old_start, max_u);

        // Must match via shifted-window scan without overflowing `hint_idx + expected.len()`.
        assert!(check_hunk_conflicts("line1\nline2\nline3\n", &parsed.files[0].hunks).is_empty());
        // And report a conflict cleanly without panicking when content differs.
        let conflicts = check_hunk_conflicts("other\ncontent\n", &parsed.files[0].hunks);
        assert_eq!(conflicts.len(), 1);
        // Empty expected slice in `find_contiguous_match` must never panic on `windows(0)`.
        assert!(find_contiguous_match(&["a"], &[], usize::MAX));
    }

    #[test]
    fn myers_diff_bounds_memory_on_oversized_and_divergent_inputs() {
        // Exceeds MAX_MYERS_EDITS (512): triggers bounded fallback cleanly.
        let old_big: String = (0..600).map(|i| format!("old_line_{i}\n")).collect();
        let new_big: String = (0..600).map(|i| format!("new_line_{i}\n")).collect();
        let diff = generate_unified_diff("big.txt", &old_big, &new_big, 3);
        let parsed = parse_unified_diff(&diff);
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.total_deletions, 600);
        assert_eq!(parsed.total_additions, 600);

        // Exceeds MAX_MYERS_INPUT_LINES (20_000): bypasses DP grid immediately.
        let old_huge: String = (0..10_005).map(|i| format!("a{i}\n")).collect();
        let new_huge: String = (0..10_005).map(|i| format!("b{i}\n")).collect();
        let huge_diff = generate_unified_diff("huge.txt", &old_huge, &new_huge, 1);
        assert!(huge_diff.contains("@@ -1,10005 +1,10005 @@"));
    }
}
