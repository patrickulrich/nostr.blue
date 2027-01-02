//! Source-level guardrails: rules about *where* certain code may live, which
//! neither the compiler nor clippy can express.
//!
//! Seven rules: a `use_drop` body may not start a task bound to the scope
//! being dropped; the platform layer imports nothing upward; zap receipts are
//! matched only by the verifier; `dangerous_inner_html` only in reviewed
//! files; object URLs only in the platform layer; a constructed
//! `document::eval` script only where values go through an escaper; and a
//! stale guard only through `use_stale_guard`.
//!
//! Every rule is a pure function over a scan root, so each runs two ways:
//! against the real `src/` tree, where what it flags must equal an explicit
//! allowlist, and against `tests/fixtures/source_hygiene/`, a small tree that
//! deliberately violates every rule — a rule that cannot fail is not a rule.
//! Each fixture is stored as `X.rs.txt`: with an `X.rs` name, `dx check`
//! reads the deliberately broken file as source and fails on it.
//!
//! What these rules are: a way for a new violation to be *noticed*. What they
//! are not: a seal. An allowlist rots (a file is renamed and its entry must
//! follow — each list is checked for that too), and a rule that reads text is
//! defeated by indirection: a script assembled somewhere the rule does not
//! look, a raw call behind a local wrapper. They deter.
//!
//! Commented-out code is not judged: every line is read with its `//`
//! comment removed, string-aware (a `//` inside `"https://…"` or `r#"…"#` is
//! content).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// One flagged place: path relative to the scan root, 1-based line, and why.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Violation {
    path: String,
    line: usize,
    reason: &'static str,
}

impl Violation {
    fn new(path: &str, line: usize, reason: &'static str) -> Self {
        Self {
            path: path.to_string(),
            line,
            reason,
        }
    }
}

fn shown(violations: &[Violation]) -> BTreeSet<String> {
    violations
        .iter()
        .map(|v| format!("{}:{}: {}", v.path, v.line, v.reason))
        .collect()
}

// ─── reading the tree ───────────────────────────────────────────────────

/// Every source file under `root`, as `(path relative to root, contents)`.
///
/// In the real tree a source file is `*.rs`. A fixture is the same text
/// under a `X.rs.txt` name — so that neither cargo nor `dx check` reads a
/// deliberately broken file as source — and is reported under the `X.rs`
/// path it stands for, which is what the rules and their allowlists compare.
/// Paths use `/` on every platform.
fn source(root: &Path) -> Vec<(String, String)> {
    let mut files = Vec::new();
    collect_files(root, &mut files);
    let mut out: Vec<(String, String)> = files
        .iter()
        .filter_map(|file| {
            let rel = file
                .strip_prefix(root)
                .unwrap_or(file)
                .to_string_lossy()
                .replace('\\', "/");
            let path = match rel.strip_suffix(".rs.txt") {
                Some(stands_for) => format!("{stands_for}.rs"),
                None if rel.ends_with(".rs") => rel,
                None => return None,
            };
            let text = std::fs::read_to_string(file).unwrap_or_default();
            Some((path, text))
        })
        .collect();
    // When scanning the real `src/` root, also include workspace member crates
    // under sibling `crates/*/src/` so rules cannot be bypassed by moving code
    // into a workspace subcrate.
    if root.file_name().and_then(|n| n.to_str()) == Some("src")
        && let Some(workspace_root) = root.parent() {
            let crates_dir = workspace_root.join("crates");
            if let Ok(entries) = std::fs::read_dir(&crates_dir) {
                let mut crate_dirs: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                crate_dirs.sort();
                for crate_dir in crate_dirs {
                    let member_src = crate_dir.join("src");
                    if !member_src.is_dir() {
                        continue;
                    }
                    let mut member_files = Vec::new();
                    collect_rust_files(&member_src, &mut member_files);
                    for file in member_files {
                        let rel = file
                            .strip_prefix(workspace_root)
                            .unwrap_or(&file)
                            .to_string_lossy()
                            .replace('\\', "/");
                        let text = std::fs::read_to_string(&file).unwrap_or_default();
                        out.push((rel, text));
                    }
                }
            }
        }
    out
}

/// Every file under `dir`, in a stable order.
fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for entry in entries {
        if entry.is_dir() {
            collect_files(&entry, out);
        } else {
            out.push(entry);
        }
    }
}

/// Every `.rs` file under `dir`.
fn collect_rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut all = Vec::new();
    collect_files(dir, &mut all);
    out.extend(all.into_iter().filter(|path| path.extension().is_some_and(|ext| ext == "rs")));
}

/// `line` up to its `//` comment. String-aware: a `//` inside a normal or a
/// raw string (`"https://…"`, `r#"…"#`) is content, not a comment.
fn without_comment(line: &str) -> &str {
    let mut i = 0;
    let mut in_string = false;
    let mut raw_end = "";
    while i < line.len() {
        let rest = &line[i..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if !raw_end.is_empty() {
            if rest.starts_with(raw_end) {
                i += raw_end.len();
                raw_end = "";
            } else {
                i += ch.len_utf8();
            }
            continue;
        }
        if in_string {
            if ch == '\\' {
                // The escaped character follows; it may be more than one byte.
                i += 1 + rest[ch.len_utf8()..].chars().next().map_or(0, char::len_utf8);
                continue;
            }
            if ch == '"' {
                in_string = false;
            }
            i += ch.len_utf8();
            continue;
        }
        let starts_raw = ch == 'r'
            && rest[ch.len_utf8()..]
                .chars()
                .next()
                .is_some_and(|next| next == '"' || next == '#')
            && (i == 0 || !(line[..i].chars().next_back().is_some_and(|prev| {
                prev.is_alphanumeric() || prev == '_'
            })));
        if starts_raw {
            let mut hashes = 0;
            let mut after = &rest[ch.len_utf8()..];
            while after.starts_with('#') {
                hashes += 1;
                after = &after[1..];
            }
            raw_end = match (hashes, after.starts_with('"')) {
                (0, true) => "\"",
                (1, true) => "\"#",
                (2, true) => "\"##",
                _ => "",
            };
            if !raw_end.is_empty() {
                i = line.len() - after[1..].len();
                continue;
            }
        }
        if ch == '"' {
            in_string = true;
            i += ch.len_utf8();
            continue;
        }
        if rest.starts_with("//") {
            return &line[..i];
        }
        i += ch.len_utf8();
    }
    line
}

/// Whether the byte at `at` in `text` is code rather than comment.
fn is_code(text: &str, at: usize) -> bool {
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    at - line_start < without_comment(&text[line_start..]).len()
}

/// The text inside the bracket that starts at `text[open]` (a `(` or `{`),
/// up to its matching close. String-aware, so brackets inside a normal
/// string literal do not count.
fn delimited(text: &str, open: usize) -> &str {
    let (open_ch, close_ch) = if text.as_bytes()[open] == b'(' {
        (b'(', b')')
    } else {
        (b'{', b'}')
    };
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut i = open;
    let mut in_string = false;
    while i < bytes.len() {
        if in_string {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        let b = bytes[i];
        if b == b'"' {
            in_string = true;
        } else if b == open_ch {
            depth += 1;
        } else if b == close_ch {
            depth -= 1;
            if depth == 0 {
                return &text[open + 1..i];
            }
        }
        i += 1;
    }
    &text[open + 1..]
}

fn line_of(text: &str, byte: usize) -> usize {
    text[..byte].bytes().filter(|b| *b == b'\n').count() + 1
}

/// Whether `literal` holds a `{…}` interpolation, as opposed to the escaped
/// braces `{{` and `}}`.
fn has_placeholder(literal: &str) -> bool {
    let bytes = literal.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'{' && bytes[i + 1] != b'{' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] != b'}' && bytes[j] != b'{' {
                j += 1;
            }
            if j < bytes.len()
                && bytes[j] == b'}'
                && (j + 1 >= bytes.len() || bytes[j + 1] != b'}')
            {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// The first string literal in `s` (a normal or a raw one), its quotes
/// removed, starting where `s` begins.
fn first_string_literal(s: &str) -> Option<&str> {
    let s = s.trim_start();
    let raw = s.starts_with('r') && !s.starts_with("\"") && s.strip_prefix('r') != Some("");
    let (hashes, after_prefix) = if raw {
        let body = &s[1..];
        let hashes = body.bytes().take_while(|b| *b == b'#').count();
        (hashes, &body[hashes..])
    } else {
        (0, s)
    };
    let inner = after_prefix.strip_prefix('"')?;
    if hashes == 0 {
        let bytes = inner.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                return Some(&inner[..i]);
            }
            i += 1;
        }
        None
    } else {
        let close = format!("\"{}", "#".repeat(hashes));
        inner.find(close.as_str()).map(|end| &inner[..end])
    }
}

/// Byte offsets of every code occurrence of `needle` in `text`.
fn code_occurrences<'a>(text: &'a str, needle: &'a str) -> impl Iterator<Item = usize> + 'a {
    text.match_indices(needle)
        .filter(move |(i, _)| is_code(text, *i))
        .map(|(i, _)| i)
}

// ─── rule 1: a use_drop body must not spawn a scope-bound task ─────────
//
// `use_drop` runs while the component's scope is being torn down. A task it
// starts with the scope-bound `spawn` belongs to that scope and is dropped
// before it is ever polled, so the cleanup silently never runs. The forever
// spawns take their own scope.

const SCOPE_BOUND_SPAWNS: &[&str] = &["spawn(", "spawn_catch_unwind("];

fn scope_bound_spawn_in_use_drop(root: &Path) -> Vec<Violation> {
    const REASON: &str = "a use_drop call spawns a scope-bound task: it is dropped with the scope before it runs; use spawn_forever_catch_unwind";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        for at in code_occurrences(text, "use_drop(") {
            let Some(open) = text[at..].find('(').map(|o| at + o) else {
                continue;
            };
            let call = delimited(text, open);
            let call: String = call.lines().map(without_comment).collect::<Vec<_>>().join("\n");
            for name in SCOPE_BOUND_SPAWNS {
                for (index, _) in call.match_indices(name) {
                    // Not the tail of a longer name (`forever_spawn(`).
                    let starts_word = call[..index]
                        .chars()
                        .next_back()
                        .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
                    if starts_word {
                        found.push(Violation::new(
                            path,
                            line_of(text, at) + call[..index].matches('\n').count(),
                            REASON,
                        ));
                    }
                }
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

// ─── rule 2: the platform layer does not import upward ──────────────────
//
// `src/platform/` hides the platform behind one API and sits below hooks,
// routes, components and stores. A platform file that reaches up into one of
// them makes the platform layer depend on the UI it is supposed to serve.
// From `utils` it takes only the leaves that depend on no platform themselves.

const UPWARD_MODULES: &[&str] = &["hooks", "routes", "components", "stores"];
const LATERAL_UTILS_LEAVES: &[&str] = &["text", "format", "nips::nip101e", "workout_merger"];

fn platform_imports_upward(root: &Path) -> Vec<Violation> {
    const UPWARD: &str = "src/platform imports an upper layer (hooks, routes, components, stores): pass the behaviour in, or move the code up";
    const LATERAL: &str = "src/platform imports a utils module that is not a sanctioned lateral leaf (text, format, nips::nip101e, workout_merger)";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        if !path.starts_with("platform/") && !path.starts_with("crates/platform/src/") {
            continue;
        }
        let lines: Vec<&str> = text.lines().map(without_comment).collect();
        for (i, code) in lines.iter().enumerate() {
            for module in UPWARD_MODULES {
                let needle = format!("{module}::");
                for (index, _) in code.match_indices(&needle) {
                    let is_path_segment = code[..index]
                        .chars()
                        .next_back()
                        .is_some_and(|c| c == ':' || c == '{' || c == ' ' || c == ',');
                    if is_path_segment {
                        found.push(Violation::new(path, i + 1, UPWARD));
                    }
                }
            }
            for (index, _) in code.match_indices("crate::utils::") {
                let rest = &code[index + "crate::utils::".len()..];
                let imported: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == ':')
                    .collect();
                // `use crate::utils::text;` names the leaf itself; a path
                // through it starts with `leaf::`.
                let is_leaf = LATERAL_UTILS_LEAVES
                    .iter()
                    .any(|leaf| imported == *leaf || imported.starts_with(&format!("{leaf}::")));
                if !is_leaf {
                    found.push(Violation::new(path, i + 1, LATERAL));
                }
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

// ─── rule 3: zap receipts are matched only by the verifier ──────────────
//
// A kind-9735 receipt is remote input. Pairing a receipt with what it claims
// to have paid — reading its `bolt11` or `preimage` tag to take an amount or
// check a payment — is verification, and lives in `utils/nips/nip57_verify.rs`
// and in the aggregation service that wraps it. Anywhere else, a verified
// receipt comes from `aggregation::verified_zap`.

const ZAP_SANCTIONED: &[&str] = &[
    "crates/core/src/utils/nips/nip57_verify.rs",
    "utils/nips/dip03.rs",
    "services/aggregation/",
    // Classifies legacy kind:9735 #bch-tip events strictly by ensuring NO bolt11 tag is present.
    "crates/protocol/src/nips/bch_tips.rs",
];

fn zap_receipt_matching_outside_verifier(root: &Path) -> Vec<Violation> {
    const REASON: &str = "reads a zap receipt's bolt11/preimage/description tag outside the verifier: take amounts and identities from aggregation::verified_zap";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        if ZAP_SANCTIONED.iter().any(|s| path.starts_with(s)) {
            continue;
        }
        let raw_lines: Vec<&str> = text.lines().collect();
        let in_test = test_module_lines(&raw_lines);
        let lines: Vec<(usize, &str, bool)> = raw_lines
            .iter()
            .enumerate()
            .map(|(i, line)| (i + 1, without_comment(line), in_test[i]))
            .collect();
        let names_receipt = lines.iter().any(|(_, code, is_test)| {
            !*is_test && (code.contains("Kind::ZapReceipt") || code.contains("9735"))
        });
        if !names_receipt {
            continue;
        }
        for (line, code, is_test) in lines {
            if is_test {
                continue;
            }
            let reads_receipt_tag = code.contains("\"bolt11\"")
                || code.contains("\"preimage\"")
                || code.contains("== \"description\"")
                || code.contains("== Some(\"description\")");
            if reads_receipt_tag {
                found.push(Violation::new(path, line, REASON));
            }
        }
    }
    found
}

// ─── rule 4: dangerous_inner_html only in reviewed files ────────────────
//
// `dangerous_inner_html` renders whatever it is given. The files below are
// the ones that used it when this rule was introduced — the set the view
// layer's security pass left in place (content sanitized with ammonia, or
// HTML the code built itself). The list is the point of the rule: a new file
// cannot start using it without being added here, and adding it is the
// moment to look at what that file hands to it.

const INNER_HTML_SANCTIONED: &[&str] = &[
    "crates/shared-ui/src/components/article_content.rs",
    "crates/code/src/components/code/readme_viewer.rs",
    "crates/shared-ui/src/components/markdown_editor.rs",
    "crates/knowledge-base/src/components/publication/asciidoc_content.rs",
    "crates/shared-ui/src/components/publish_confirm_dialog.rs",
    "components/rich_content/embeds.rs",
    "crates/shared-ui/src/components/sanitized_markdown.rs",
    "crates/events-places/src/components/viewers/calendar_event_viewer/details.rs",
    "crates/audio/src/components/viewers/podcast_episode_viewer.rs",
    "crates/ai-chat/src/routes/mod.rs",
    "crates/audio/src/routes/music/rss_album.rs",
    "crates/audio/src/routes/music/rss_artist.rs",
    "crates/audio/src/routes/podcast/podcast_rss_detail.rs",
];

fn dangerous_inner_html_outside_sanctioned(root: &Path) -> Vec<Violation> {
    const REASON: &str = "dangerous_inner_html in a file that has not been reviewed for it: sanitize first, then add the file to the sanctioned list";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        if INNER_HTML_SANCTIONED.contains(&path.as_str()) {
            continue;
        }
        for at in code_occurrences(text, "dangerous_inner_html") {
            found.push(Violation::new(path, line_of(text, at), REASON));
        }
    }
    found
}

// ─── rule 5: object URLs are created and released by the platform layer ─
//
// An object URL that is never revoked leaks its Blob for the life of the
// document; one revoked too early makes what it feeds silently fail (a
// download on Safari and Firefox, a preview that never paints). Both are
// mistakes in the lifetime, so the lifetime has one owner.

const OBJECT_URL_OWNERS: &[&str] = &["platform/download.rs", "crates/platform/src/download.rs"];

fn object_url_calls_outside_platform(root: &Path) -> Vec<Violation> {
    const REASON: &str = "a raw object-URL call: create and release object URLs through platform::download";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        if OBJECT_URL_OWNERS.contains(&path.as_str()) {
            continue;
        }
        for needle in ["web_sys::Url::create_object_url", "web_sys::Url::revoke_object_url"] {
            for at in code_occurrences(text, needle) {
                found.push(Violation::new(path, line_of(text, at), REASON));
            }
        }
    }
    found
}

// ─── rule 6: a constructed eval script routes values through an escaper ─
//
// `document::eval` runs whatever text it is given. A value interpolated into
// that text with `format!` is script unless it is made a JS string literal
// first (`js_string_literal`) or JSON-encoded (`serde_json`); a number needs
// neither. A file that builds a script must use one of the escapers — or be
// on the list below, which records, file by file, that every value it
// interpolates is a number.
//
// Two looks: at the call itself, and at every `format!` in a file that calls
// eval whose literal names a browser global — that second one is what
// catches a script assembled before the call, through a local wrapper.

const SCRIPT_ESCAPERS: &[&str] = &[
    "js_string_literal",
    "serde_json::to_string",
    "serde_json::to_value",
];
const BROWSER_GLOBALS: &[&str] = &[
    "document.",
    "window.",
    "navigator.",
    "localStorage",
    "sessionStorage",
];
const NUMBER_ONLY_EVAL_FILES: &[(&str, &str)] = &[
    ("crates/shared-ui/src/components/mention_autocomplete.rs", "interpolates a list index"),
    ("crates/audio/src/components/music/player/expanded_seek_bar.rs", "interpolates a pointer coordinate"),
    ("crates/audio/src/components/podcast/transcript.rs", "interpolates a cue index"),
    ("stores/ui/scroll_restore.rs", "interpolates a scroll offset"),
];

fn eval_scripts_without_escaper(root: &Path) -> Vec<Violation> {
    const REASON: &str = "builds a document::eval script without making interpolated values JS string literals (js_string_literal or serde_json)";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        let calls_eval = code_occurrences(text, "document::eval").next().is_some();
        if !calls_eval || SCRIPT_ESCAPERS.iter().any(|e| text.contains(e)) {
            continue;
        }
        let mut first_hit: Option<usize> = None;
        let mut note = |line: usize| first_hit = Some(first_hit.map_or(line, |h| h.min(line)));
        // At the call: the argument is a constructed script.
        for at in code_occurrences(text, "document::eval") {
            let Some(open) = text[at..].find('(').map(|o| at + o) else {
                continue;
            };
            let arg = delimited(text, open);
            if (arg.contains("format!(") || arg.contains("concat!(")) && has_placeholder(arg) {
                note(line_of(text, at));
            }
        }
        // In the file: a `format!` whose literal is script.
        for at in code_occurrences(text, "format!") {
            let Some(open) = text[at + "format!".len()..]
                .find('(')
                .map(|o| at + "format!".len() + o)
            else {
                continue;
            };
            let args = delimited(text, open);
            if let Some(literal) = first_string_literal(args)
                && has_placeholder(literal)
                    && BROWSER_GLOBALS.iter().any(|g| literal.contains(g))
                {
                    note(line_of(text, at));
                }
        }
        if let Some(line) = first_hit {
            found.push(Violation::new(path, line, REASON));
        }
    }
    found
}

// ─── rule 7: a stale guard is use_stale_guard ───────────────────────────

/// The one module that names a signal like a stamp and is right to: it is
/// the guard itself.
const STALE_GUARD_OWNER: &str = "crates/ui/src/use_stale_guard.rs";

/// The counters that stay signals, each with why it is not a stamp.
const KEPT_COUNTERS: &[(&str, &str, &str)] = &[
    (
        "components/profile_editor_modal.rs",
        "payto_row_seq",
        "generates row keys, and jumps to the row count",
    ),
    (
        "crates/knowledge-base/src/components/book_picker_modal.rs",
        "publications_version",
        "is bumped when the publications load, and read as an effect dependency: a change trigger, not a stamp",
    ),
    (
        "routes/layout.rs",
        "android_back_nonce",
        "is the back-button nonce the platform publishes",
    ),
    (
        "routes/layout.rs",
        "last_handled_android_back_nonce",
        "remembers the last back-button nonce it handled",
    ),
];

/// Whether a binding's name says it is a stamp.
fn names_a_stamp(name: &str) -> bool {
    ["gen", "generation", "version", "token", "nonce", "request_id"]
        .iter()
        .any(|word| name.contains(word))
}

/// The name a `let NAME = use_signal(|| 0…)` line binds, when it is a
/// zero-initialised signal.
fn zero_initialised_signal(code: &str) -> Option<&str> {
    let rest = code.strip_prefix("let ")?;
    let rest = rest.strip_prefix("mut ").unwrap_or(rest);
    let (binding, initialiser) = rest.split_once('=')?;
    let name = binding.split(':').next()?.trim();
    let starts_at_zero = initialiser
        .trim()
        .strip_prefix("use_signal(|| 0")
        .is_some_and(|after| after.starts_with([')', 'u']));
    (starts_at_zero && !name.is_empty()).then_some(name)
}

/// A hand-rolled stale guard: a zero-initialised signal whose name says it
/// is a stamp. The guard is `use_stale_guard()` (`bump` before the work,
/// `is_stale` when the answer comes back); the named exceptions are in
/// [`KEPT_COUNTERS`], and each entry is checked to still be there.
fn hand_rolled_stale_guards(root: &Path) -> Vec<Violation> {
    let mut found = Vec::new();
    for (path, text) in source(root) {
        if path == STALE_GUARD_OWNER {
            continue;
        }
        for (i, line) in text.lines().enumerate() {
            let code = without_comment(line).trim_start();
            let Some(name) = zero_initialised_signal(code) else {
                continue;
            };
            if !names_a_stamp(name) {
                continue;
            }
            let kept = KEPT_COUNTERS
                .iter()
                .any(|(file, kept_name, _)| *file == path && *kept_name == name);
            if !kept {
                found.push(Violation::new(
                    &path,
                    i + 1,
                    "a zero-initialised signal named like a stamp is a hand-rolled stale guard: use use_stale_guard()",
                ));
            }
        }
    }
    found
}

// ─── the real tree ──────────────────────────────────────────────────────

fn src_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}

#[test]
fn no_use_drop_call_spawns_a_scope_bound_task() {
    assert_eq!(
        shown(&scope_bound_spawn_in_use_drop(&src_root())),
        BTreeSet::new(),
        "a use_drop body must use spawn_forever_catch_unwind (or spawn_detached)"
    );
}

#[test]
fn the_platform_layer_does_not_import_upward() {
    assert_eq!(
        shown(&platform_imports_upward(&src_root())),
        BTreeSet::new(),
        "src/platform must not import hooks, routes, components or stores, and from utils only the lateral leaves"
    );
}

#[test]
fn zap_receipts_are_matched_only_by_the_verifier() {
    assert_eq!(
        shown(&zap_receipt_matching_outside_verifier(&src_root())),
        BTreeSet::new(),
        "take zap amounts and identities from aggregation::verified_zap"
    );
}

fn resolve_source_path(entry: &str) -> PathBuf {
    if entry.starts_with("crates/") {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(entry)
    } else {
        src_root().join(entry)
    }
}

#[test]
fn dangerous_inner_html_is_confined_to_reviewed_files() {
    assert_eq!(
        shown(&dangerous_inner_html_outside_sanctioned(&src_root())),
        BTreeSet::new()
    );
    // The list must not rot in the other direction either: every entry is a
    // real file that still uses it.
    for entry in INNER_HTML_SANCTIONED {
        let full = resolve_source_path(entry);
        assert!(
            full.is_file(),
            "stale sanctioned-inner-html entry: `{entry}` no longer exists"
        );
        let text = std::fs::read_to_string(&full).unwrap();
        assert!(
            code_occurrences(&text, "dangerous_inner_html").next().is_some(),
            "stale sanctioned-inner-html entry: `{entry}` no longer uses dangerous_inner_html"
        );
    }
}

#[test]
fn object_urls_are_owned_by_the_platform_layer() {
    assert_eq!(
        shown(&object_url_calls_outside_platform(&src_root())),
        BTreeSet::new()
    );
}

#[test]
fn a_stale_guard_is_use_stale_guard() {
    assert_eq!(
        shown(&hand_rolled_stale_guards(&src_root())),
        BTreeSet::new(),
        "take stamps from use_stale_guard, not from a counter of your own"
    );
    // Every kept counter is still there, under the name it was kept under:
    // a removed one makes its entry stale, a renamed one is a new guard.
    for (file, name, _) in KEPT_COUNTERS {
        let text = std::fs::read_to_string(resolve_source_path(file)).unwrap();
        let declared = text
            .lines()
            .filter_map(|line| zero_initialised_signal(without_comment(line).trim_start()))
            .any(|declared| declared == *name);
        assert!(
            declared,
            "stale kept-counter entry: `{file}` no longer declares a signal `{name}`"
        );
    }
}

#[test]
fn a_constructed_eval_script_routes_values_through_an_escaper() {
    let violations = eval_scripts_without_escaper(&src_root());
    let files: BTreeSet<&str> = violations.iter().map(|v| v.path.as_str()).collect();
    let numeric_only: BTreeSet<&str> = NUMBER_ONLY_EVAL_FILES.iter().map(|(f, _)| *f).collect();
    assert_eq!(
        files,
        numeric_only,
        "a file that builds a document::eval script must use js_string_literal / serde_json, or be recorded as interpolating numbers only\n{}",
        shown(&violations).into_iter().collect::<Vec<_>>().join("\n")
    );
}

// ─── the fixtures: every rule fails on a deliberate violation ───────────

fn fixture_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/source_hygiene")
}

#[test]
fn every_rule_fails_on_its_fixture() {
    let root = fixture_root();
    let flagged = |what: &str, got: &BTreeSet<String>, needle: &str| {
        assert!(
            got.iter().any(|v| v.contains(needle)),
            "{what}: the rule did not flag its fixture\n{:?}",
            got
        );
    };

    let drops = shown(&scope_bound_spawn_in_use_drop(&root));
    flagged("use_drop", &drops, "component.rs:5");

    let upward = shown(&platform_imports_upward(&root));
    flagged("platform upward", &upward, "platform/upward.rs:2");
    flagged("platform lateral", &upward, "platform/upward.rs:3");

    let zaps = shown(&zap_receipt_matching_outside_verifier(&root));
    flagged("zap receipts", &zaps, "other/zap.rs:4");
    let paths: BTreeSet<&str> = zaps.iter().map(|v| v.split(':').next().unwrap_or("")).collect();
    assert_eq!(
        paths,
        BTreeSet::from(["other/zap.rs"]),
        "only the unsanctioned fixture is flagged: {zaps:?}"
    );

    let html = shown(&dangerous_inner_html_outside_sanctioned(&root));
    flagged("dangerous_inner_html", &html, "component.rs:9");

    let urls = shown(&object_url_calls_outside_platform(&root));
    flagged("object urls", &urls, "other/object_url.rs:2");
    let paths: BTreeSet<&str> = urls.iter().map(|v| v.split(':').next().unwrap_or("")).collect();
    assert_eq!(
        paths,
        BTreeSet::from(["other/object_url.rs"]),
        "only the unsanctioned fixture is flagged: {urls:?}"
    );

    let evals = shown(&eval_scripts_without_escaper(&root));
    flagged("eval", &evals, "component.rs:8");

    let guards = shown(&hand_rolled_stale_guards(&root));
    flagged("stale guard", &guards, "other/stale_guard.rs:4");
    let paths: BTreeSet<&str> = guards.iter().map(|v| v.split(':').next().unwrap_or("")).collect();
    assert_eq!(
        paths,
        BTreeSet::from(["other/stale_guard.rs"]),
        "only the hand-rolled guard is flagged: {guards:?}"
    );

    let overlays = shown(&raw_fixed_inset_overlays(&root));
    flagged("raw fixed inset-0 overlay", &overlays, "other/raw_overlay.rs:2");
    let paths: BTreeSet<&str> = overlays.iter().map(|v| v.split(':').next().unwrap_or("")).collect();
    assert_eq!(
        paths,
        BTreeSet::from(["other/raw_overlay.rs"]),
        "only the unsanctioned raw overlay fixture is flagged: {overlays:?}"
    );

    let self_borrows = shown(&same_statement_signal_self_borrows(&root));
    flagged("self-borrow write", &self_borrows, "other/self_borrow_assign.rs:2");
    flagged("multiline self-borrow write", &self_borrows, "other/self_borrow_assign.rs:3");
    flagged("self-borrow set", &self_borrows, "other/self_borrow_assign.rs:5");
    let paths: BTreeSet<&str> = self_borrows
        .iter()
        .map(|v| v.split(':').next().unwrap_or(""))
        .collect();
    assert_eq!(
        paths,
        BTreeSet::from(["other/self_borrow_assign.rs"]),
        "only the self-overlapping signal write fixture is flagged: {self_borrows:?}"
    );

    let legacy_palette = shown(&legacy_surface_or_text_classes(&root));
    flagged("legacy surface/text class", &legacy_palette, "other/legacy_palette.rs:2");
    let paths: BTreeSet<&str> = legacy_palette
        .iter()
        .map(|v| v.split(':').next().unwrap_or(""))
        .collect();
    assert_eq!(
        paths,
        BTreeSet::from(["other/legacy_palette.rs"]),
        "only the legacy palette fixture is flagged: {legacy_palette:?}"
    );

    let payment_uris = shown(&ungated_external_payment_uri_hrefs(&root));
    flagged("ungated external payment URI href", &payment_uris, "other/ungated_payment_uri.rs:3");
    flagged("ungated scruple URI href", &payment_uris, "other/ungated_payment_uri.rs:4");
    flagged("ungated scash URI href", &payment_uris, "other/ungated_payment_uri.rs:5");
    flagged("ungated bitcoincash URI href", &payment_uris, "other/ungated_payment_uri.rs:6");
    flagged("ungated spark URI href", &payment_uris, "other/ungated_payment_uri.rs:7");
    let paths: BTreeSet<&str> = payment_uris
        .iter()
        .map(|v| v.split(':').next().unwrap_or(""))
        .collect();
    assert_eq!(
        paths,
        BTreeSet::from(["other/ungated_payment_uri.rs"]),
        "only the ungated payment URI fixture is flagged: {payment_uris:?}"
    );

    let global_maps = shown(&maps_in_global_signals(&root));
    flagged("GlobalSignal<HashMap>", &global_maps, "other/global_signal_map.rs:2");
    flagged("GlobalSignal<BTreeMap>", &global_maps, "other/global_signal_map.rs:3");
    flagged("GlobalSignal<LruCache>", &global_maps, "other/global_signal_map.rs:4");
    let paths: BTreeSet<&str> = global_maps
        .iter()
        .map(|v| v.split(':').next().unwrap_or(""))
        .collect();
    assert_eq!(
        paths,
        BTreeSet::from(["other/global_signal_map.rs"]),
        "only the GlobalSignal map fixture is flagged: {global_maps:?}"
    );

    let composer_routes = shown(&composer_shell_routes_missing_from_is_composer(&root));
    flagged("unregistered ComposerShell route", &composer_routes, "routes/unregistered_new.rs:2");
    let paths: BTreeSet<&str> = composer_routes
        .iter()
        .map(|v| v.split(':').next().unwrap_or(""))
        .collect();
    assert_eq!(
        paths,
        BTreeSet::from(["routes/unregistered_new.rs"]),
        "only the unregistered composer route fixture is flagged: {composer_routes:?}"
    );

    let blankets = shown(&file_level_dead_code_or_unused_imports_allows(&root));
    flagged("blanket dead_code allow", &blankets, "other/blanket_allow.rs:1");
    flagged("blanket unused_imports allow", &blankets, "other/blanket_allow.rs:2");
    assert_eq!(
        blankets.len(),
        2,
        "only the two active blanket allows in other/blanket_allow.rs should be flagged: {blankets:?}"
    );

    let orphans = shown(&uncompiled_orphan_rs_files(&root.join("orphan_tree")));
    flagged("uncompiled orphan .rs file", &orphans, "orphan.rs:1");
    assert_eq!(
        orphans.len(),
        1,
        "only orphan.rs should be flagged in orphan_tree: {orphans:?}"
    );

    let dead_comps = shown(&dead_components(&root));
    flagged("dead #[component]", &dead_comps, "components/dead_widget.rs:9");
    let paths: BTreeSet<&str> = dead_comps
        .iter()
        .map(|v| v.split(':').next().unwrap_or(""))
        .collect();
    assert_eq!(
        paths,
        BTreeSet::from(["components/dead_widget.rs"]),
        "only DeadWidget in components/dead_widget.rs should be flagged: {dead_comps:?}"
    );
    assert_eq!(
        dead_comps.len(),
        1,
        "LiveWidget must not be flagged alongside DeadWidget: {dead_comps:?}"
    );

    let dc_refs = shown(&direct_dioxus_core_references(&root));
    flagged("dioxus_core import", &dc_refs, "other/dioxus_08_compat.rs:1");
    flagged("dioxus::dioxus_core path", &dc_refs, "other/dioxus_08_compat.rs:2");
    assert_eq!(
        dc_refs.len(),
        2,
        "only the two dioxus_core usages in other/dioxus_08_compat.rs should be flagged: {dc_refs:?}"
    );

    let removed_08 = shown(&removed_dioxus_08_apis(&root));
    flagged("ImageData / load_error", &removed_08, "other/dioxus_08_compat.rs:3");
    flagged("onmount alias", &removed_08, "other/dioxus_08_compat.rs:4");
    flagged("DIOXUS_* env var", &removed_08, "other/dioxus_08_compat.rs:5");
    flagged("Portal type collision", &removed_08, "other/dioxus_08_compat.rs:6");
    assert_eq!(
        removed_08.len(),
        4,
        "only the four removed/colliding 0.8 API usages in other/dioxus_08_compat.rs should be flagged: {removed_08:?}"
    );

    let pub_stores = shown(&private_fields_in_pub_store_derives(&root));
    flagged("private field in pub Store", &pub_stores, "other/dioxus_08_compat.rs:10");
    flagged("pub(crate) field in pub Store", &pub_stores, "other/dioxus_08_compat.rs:11");
    assert_eq!(
        pub_stores.len(),
        2,
        "only non-pub fields in pub #[derive(Store)] structs should be flagged: {pub_stores:?}"
    );

    // …and commented-out code is none of the rules' business.
    for set in [&drops, &html, &evals] {
        assert!(
            !set.iter().any(|v| v.contains("commented.rs")),
            "a commented-out line is not code: {set:?}"
        );
    }
}

#[test]
fn the_line_reader_knows_a_comment_from_a_string() {
    assert_eq!(
        without_comment("let x = \"https://x//y\"; // tail"),
        "let x = \"https://x//y\"; "
    );
    assert_eq!(without_comment("let s = r#\"a // b\"#; // c"), "let s = r#\"a // b\"#; ");
    assert_eq!(without_comment("f(\"// not a comment\")"), "f(\"// not a comment\")");
    assert_eq!(without_comment("x; // dangerous_inner_html: no"), "x; ");
    // An escape followed by a multi-byte character: stepping by bytes here
    // landed inside the character.
    assert_eq!(
        without_comment("s = \"\\é\" ; // tail"),
        "s = \"\\é\" ; "
    );
    assert_eq!(without_comment("// é // ü"), "");
}

#[test]
fn a_placeholder_is_not_an_escaped_brace() {
    assert!(has_placeholder("a {} b"));
    assert!(has_placeholder("a {x:?} b"));
    assert!(!has_placeholder("a {{ b }} c"));
    assert_eq!(first_string_literal("\"a {}\", x"), Some("a {}"));
    assert_eq!(first_string_literal("  r#\"x \"q\" {a}\"# , a"), Some("x \"q\" {a}"));
    assert_eq!(first_string_literal("\"esc \\\" {}\", x"), Some("esc \\\" {}"));
    assert_eq!(first_string_literal("name.len()"), None);
}

#[test]
fn a_bracketed_body_stops_at_its_own_close() {
    assert_eq!(delimited("f(a, (b)) + 1", 1), "a, (b)");
    assert_eq!(delimited("{ x: \"}\" }", 0), " x: \"}\" ");
}

// ─── rule 8: no std clock outside the sanctioned sites ──────────────────
//
// `std::time::Instant`/`SystemTime` panic on wasm32-unknown-unknown. Every
// sanctioned site sits behind a cfg that excludes `wasm32`.

const STD_CLOCK_SANCTIONED_FILES: &[&str] = &[
    "crates/platform/src/timestamp.rs",
    "crates/core/src/stores/nostr_client/fetching/quorum.rs",
];

fn spells_std_clock(code: &str) -> Option<&'static str> {
    if code.contains("std::time::Instant") || code.contains("std::time::SystemTime") {
        return Some("std::time::Instant/SystemTime");
    }
    if let Some(rest) = code.trim_start().strip_prefix("use std::time::")
        && (rest.contains("Instant") || rest.contains("SystemTime")) {
            return Some("use std::time::…Instant/SystemTime");
        }
    None
}

/// Returns `true` if `trimmed` begins a Rust item or statement whose body ends
/// at `;` or `{ ... }` (never at a bare top-level `,`, unlike struct fields,
/// enum variants, or struct-literal fields).
fn starts_semicolon_or_block_item(trimmed: &str) -> bool {
    let mut s = trimmed;
    if let Some(rest) = s.strip_prefix("pub")
        && (rest.is_empty() || rest.starts_with([' ', '\t', '(']))
    {
        s = rest.trim_start();
        if let Some(after_paren) = s.strip_prefix('(')
            && let Some(close) = after_paren.find(')')
        {
            s = after_paren[close + 1..].trim_start();
        }
    }
    for prefix in ["async ", "unsafe ", "const ", "default "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim_start();
        }
    }
    const KEYWORDS: &[&str] = &[
        "use", "mod", "fn", "struct", "enum", "union", "trait", "impl", "type", "let", "static",
        "const", "extern", "if", "match", "for", "while", "loop", "return", "break", "continue",
    ];
    KEYWORDS.iter().any(|kw| {
        s.strip_prefix(kw)
            .is_some_and(|after| after.is_empty() || !is_ident_char(after.as_bytes()[0]))
    })
}

/// Mask every line belonging to a single Rust item, statement, expression, or
/// block decorated by a `#[cfg(...)]` attribute for which `is_matching_cfg`
/// returns `true`.
///
/// Uses `mask_strings_and_comments` so `;`, `{`, `}`, `[`, `]` inside strings
/// or comments never confuse item boundaries:
/// - Handles multi-line `#[cfg(all(...))]` attributes and stacked attributes.
/// - Stops at top-level `;` (or `,` for struct/enum fields) BEFORE any `{`, so
///   `#[cfg(test)] use foo;` or `#[cfg(feature = "external_payment_uris")] use foo;`
///   never swallows subsequent production code or blocks.
/// - When `{` opens before `;`, tracks balanced `{`/`}` on masked code
///   (continuing across chained `else` / `else if` blocks) until depth returns to 0.
fn cfg_item_lines(lines: &[&str], is_matching_cfg: impl Fn(&str) -> bool) -> Vec<bool> {
    let n = lines.len();
    let mut marked = vec![false; n];
    if n == 0 {
        return marked;
    }
    let joined = lines.join("\n");
    let masked = mask_strings_and_comments(&joined);
    let masked_lines: Vec<&str> = masked.split('\n').collect();

    let mut i = 0;
    while i < n {
        let trimmed_i = without_comment(lines[i]).trim_start();
        if !trimmed_i.starts_with("#[cfg(") {
            i += 1;
            continue;
        }
        // 1. Collect the full `#[cfg(...)]` attribute (may span multiple lines).
        let mut attr_text = String::new();
        let mut attr_brackets = 0i32;
        let mut attr_end_line = i;
        let mut tail_after_attr: Option<(usize, usize)> = None;
        let mut j = i;
        while j < n {
            let raw_code = without_comment(lines[j]);
            let ml = masked_lines.get(j).copied().unwrap_or("");
            if j > i {
                attr_text.push(' ');
            }
            attr_text.push_str(raw_code.trim());
            let mut closed_at = None;
            for (k, &b) in ml.as_bytes().iter().enumerate() {
                if b == b'[' {
                    attr_brackets += 1;
                } else if b == b']' {
                    attr_brackets -= 1;
                    if attr_brackets <= 0 {
                        closed_at = Some(k + 1);
                        break;
                    }
                }
            }
            attr_end_line = j;
            j += 1;
            if let Some(after_idx) = closed_at {
                if !ml[after_idx..].trim().is_empty() {
                    tail_after_attr = Some((attr_end_line, after_idx));
                }
                break;
            }
        }
        if !is_matching_cfg(&attr_text) {
            i = j;
            continue;
        }
        for flag in &mut marked[i..=attr_end_line] {
            *flag = true;
        }

        // 2. Skip blank/comment lines and stacked `#[...]` attributes attached to the same item.
        let mut cur_line = j;
        let mut start_col = 0usize;
        if let Some((line_idx, col)) = tail_after_attr {
            cur_line = line_idx;
            start_col = col;
        } else {
            while cur_line < n {
                let t = masked_lines.get(cur_line).copied().unwrap_or("").trim();
                if t.is_empty() {
                    marked[cur_line] = true;
                    cur_line += 1;
                    continue;
                }
                if t.starts_with("#[") {
                    let mut stacked_brackets = 0i32;
                    while cur_line < n {
                        marked[cur_line] = true;
                        let ml = masked_lines.get(cur_line).copied().unwrap_or("");
                        let mut closed_at = None;
                        for (k, &b) in ml.as_bytes().iter().enumerate() {
                            if b == b'[' {
                                stacked_brackets += 1;
                            } else if b == b']' {
                                stacked_brackets -= 1;
                                if stacked_brackets <= 0 {
                                    closed_at = Some(k + 1);
                                    break;
                                }
                            }
                        }
                        if let Some(after_idx) = closed_at {
                            if !ml[after_idx..].trim().is_empty() {
                                start_col = after_idx;
                                break;
                            }
                            cur_line += 1;
                            break;
                        }
                        cur_line += 1;
                    }
                    if start_col > 0 {
                        break;
                    }
                    continue;
                }
                break;
            }
        }

        // 3. Mark the single decorated item, statement, expression, or block.
        let first_slice = masked_lines
            .get(cur_line)
            .copied()
            .unwrap_or("")
            .get(start_col..)
            .unwrap_or("")
            .trim_start();
        let allow_comma_end = !starts_semicolon_or_block_item(first_slice);

        let mut brace_depth = 0i32;
        let mut paren_depth = 0i32;
        let mut bracket_depth = 0i32;
        let mut angle_depth = 0i32;
        let mut saw_brace = false;
        while cur_line < n {
            let full_ml = masked_lines.get(cur_line).copied().unwrap_or("");
            let slice = full_ml.get(start_col..).unwrap_or("");
            start_col = 0;

            if !saw_brace
                && brace_depth == 0
                && paren_depth == 0
                && bracket_depth == 0
                && slice.trim_start().starts_with('}')
            {
                break;
            }

            marked[cur_line] = true;
            let bytes = slice.as_bytes();
            let mut done = false;
            for (k, &b) in bytes.iter().enumerate() {
                match b {
                    b'(' => paren_depth += 1,
                    b')' => paren_depth = (paren_depth - 1).max(0),
                    b'[' => bracket_depth += 1,
                    b']' => bracket_depth = (bracket_depth - 1).max(0),
                    b'<' if allow_comma_end && bytes.get(k + 1) != Some(&b'=') => {
                        angle_depth += 1;
                    }
                    b'>' if allow_comma_end
                        && (k == 0 || !matches!(bytes[k - 1], b'-' | b'=')) =>
                    {
                        angle_depth = (angle_depth - 1).max(0);
                    }
                    b'{' => {
                        brace_depth += 1;
                        saw_brace = true;
                    }
                    b'}' => {
                        if brace_depth == 0 {
                            done = true;
                            break;
                        }
                        brace_depth -= 1;
                        if saw_brace
                            && brace_depth == 0
                            && paren_depth == 0
                            && bracket_depth == 0
                        {
                            let rest = slice[k + 1..].trim();
                            if rest.starts_with("else") {
                                continue;
                            }
                            if rest.is_empty() || rest == ";" || rest == "," {
                                let mut nxt = cur_line + 1;
                                while nxt < n
                                    && masked_lines
                                        .get(nxt)
                                        .copied()
                                        .unwrap_or("")
                                        .trim()
                                        .is_empty()
                                {
                                    nxt += 1;
                                }
                                let next_is_else = rest.is_empty()
                                    && nxt < n
                                    && masked_lines
                                        .get(nxt)
                                        .copied()
                                        .unwrap_or("")
                                        .trim()
                                        .starts_with("else");
                                if !next_is_else {
                                    done = true;
                                    break;
                                }
                            }
                        }
                    }
                    b';' if brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 => {
                        done = true;
                        break;
                    }
                    b',' if allow_comma_end
                        && !saw_brace
                        && brace_depth == 0
                        && paren_depth == 0
                        && bracket_depth == 0
                        && angle_depth == 0 =>
                    {
                        done = true;
                        break;
                    }
                    _ => {}
                }
            }
            cur_line += 1;
            if done {
                break;
            }
        }
        i = cur_line.max(i + 1);
    }
    marked
}

fn is_cfg_test_attr(attr: &str) -> bool {
    let compact: String = attr.chars().filter(|c| !c.is_whitespace()).collect();
    compact == "#[cfg(test)]"
        || compact.starts_with("#[cfg(all(test,")
        || compact.starts_with("#[cfg(all(test)")
        || (compact.starts_with("#[cfg(all(")
            && (compact.contains(",test,") || compact.contains(",test)")))
}

fn test_module_lines(lines: &[&str]) -> Vec<bool> {
    cfg_item_lines(lines, is_cfg_test_attr)
}

#[test]
fn no_std_clock_outside_the_sanctioned_sites() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    let mut stack = vec![manifest.join("src")];
    if let Ok(entries) = std::fs::read_dir(manifest.join("crates")) {
        let mut crate_dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        crate_dirs.sort();
        for crate_dir in crate_dirs {
            let member_src = crate_dir.join("src");
            if member_src.is_dir() {
                stack.push(member_src);
            }
        }
    }
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&dir)
            .expect("read source dir")
            .map(|entry| entry.expect("directory entry").path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let rel = path
                .strip_prefix(manifest)
                .expect("source under workspace root")
                .to_string_lossy()
                .replace('\\', "/");
            let sanctioned = STD_CLOCK_SANCTIONED_FILES.contains(&rel.as_str());
            let text = std::fs::read_to_string(&path).expect("read source");
            let lines: Vec<&str> = text.lines().collect();
            let in_test = test_module_lines(&lines);
            for (i, line) in lines.iter().enumerate() {
                if in_test[i] {
                    continue;
                }
                if let Some(what) = spells_std_clock(without_comment(line)) {
                    offenders.push(format!(
                        "{rel}:{}: {what}{}: {}",
                        i + 1,
                        if sanctioned { " (sanctioned)" } else { "" },
                        line.trim()
                    ));
                }
            }
        }
    }
    let unsanctioned: Vec<String> = offenders
        .iter()
        .filter(|o| !o.contains("(sanctioned)"))
        .cloned()
        .collect();
    assert!(
        unsanctioned.is_empty(),
        "std clock spelled outside the sanctioned sites — it panics on wasm32-unknown-unknown; \
         use `universal_time::Instant` (a monotonic clock) or `platform::timestamp` (wall clock):\n{}",
        unsanctioned.join("\n")
    );
    let mut seen = BTreeSet::new();
    for o in &offenders {
        seen.insert(o.split(':').next().unwrap_or("").to_string());
    }
    for file in STD_CLOCK_SANCTIONED_FILES {
        assert!(
            seen.contains(*file),
            "`{file}` is on STD_CLOCK_SANCTIONED_FILES but no longer spells a std clock — remove it"
        );
    }
}

// ─── rule 9: no raw `fixed inset-0` overlays outside crates/ui ──────────
//
// Dialogs, drawers, dropdown click-catchers, and loading overlays live in
// `crates/ui` (`Modal`, `Sheet`, `ActionMenuPanel`, `PopoverBackdrop`,
// `FullScreenLoading`) so focus trapping, Escape, overlay stacking, and
// Android back-button dismissal stay consistent. Only full-viewport media /
// map canvases and immersive fullscreen players belong on the allowlist.

const RAW_OVERLAY_SANCTIONED: &[&str] = &[
    "crates/shared-ui/src/components/media/lightbox.rs",
    "crates/audio/src/components/music/player/player_expanded.rs",
    "components/stories/viewer.rs",
];

fn raw_fixed_inset_overlays(root: &Path) -> Vec<Violation> {
    const REASON: &str = "raw `fixed inset-0` overlay outside crates/ui: use Modal, Sheet, ActionMenuPanel, PopoverBackdrop, or FullScreenLoading";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        if path.starts_with("crates/ui/") || RAW_OVERLAY_SANCTIONED.contains(&path.as_str()) {
            continue;
        }
        let raw_lines: Vec<&str> = text.lines().collect();
        let in_test = test_module_lines(&raw_lines);
        for (i, line) in raw_lines.iter().enumerate() {
            if in_test[i] {
                continue;
            }
            if without_comment(line).contains("fixed inset-0") {
                found.push(Violation::new(path, i + 1, REASON));
            }
        }
    }
    found
}

#[test]
fn no_raw_fixed_inset_overlay() {
    assert_eq!(
        shown(&raw_fixed_inset_overlays(&src_root())),
        BTreeSet::new(),
        "dialogs, drawers, dropdowns, and loading screens must use crates/ui primitives"
    );
    for entry in RAW_OVERLAY_SANCTIONED {
        let full = resolve_source_path(entry);
        assert!(
            full.is_file(),
            "stale RAW_OVERLAY_SANCTIONED entry: `{entry}` no longer exists"
        );
        let text = std::fs::read_to_string(&full).unwrap();
        assert!(
            text.lines().any(|l| without_comment(l).contains("fixed inset-0")),
            "stale RAW_OVERLAY_SANCTIONED entry: `{entry}` no longer contains `fixed inset-0`"
        );
    }
}

// ─── rule 10: no same-statement overlapping signal write + borrow ───────
//
// In Rust, `*SIG.write() = SIG.peek().saturating_add(1);` or
// `SIG.set(*SIG.read() + 1);` evaluates the RHS / argument first and keeps its
// temporary `ReadableRef` alive until the end of the statement — overlapping
// with `SIG.write()` / `SIG.set()` and panicking at runtime with
// `AlreadyBorrowed(AlreadyBorrowedError)`. Use `SIG.with_mut(|v| ...)` or bind
// the read into a separate `let` statement before writing.

/// Replace string literals and line comments with spaces while keeping byte
/// offsets and newlines identical, so token scans never match text inside
/// strings or comments.
fn mask_strings_and_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (idx, line) in text.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let code = without_comment(line);
        let bytes = code.as_bytes();
        let mut i = 0;
        let mut in_string = false;
        let mut raw_end: &str = "";
        while i < bytes.len() {
            if !raw_end.is_empty() {
                if code[i..].starts_with(raw_end) {
                    for _ in 0..raw_end.len() {
                        out.push(' ');
                    }
                    i += raw_end.len();
                    raw_end = "";
                } else {
                    let ch = code[i..].chars().next().unwrap();
                    out.push(' ');
                    i += ch.len_utf8();
                }
                continue;
            }
            if in_string {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    out.push(' ');
                    let next_len = code[i + 1..].chars().next().map_or(0, char::len_utf8);
                    out.push(' ');
                    i += 1 + next_len;
                    continue;
                }
                if bytes[i] == b'"' {
                    in_string = false;
                }
                let ch = code[i..].chars().next().unwrap();
                out.push(' ');
                i += ch.len_utf8();
                continue;
            }
            let ch = code[i..].chars().next().unwrap();
            let starts_raw = ch == 'r'
                && code[i + 1..]
                    .chars()
                    .next()
                    .is_some_and(|next| next == '"' || next == '#')
                && (i == 0
                    || !code[..i]
                        .chars()
                        .next_back()
                        .is_some_and(|prev| prev.is_alphanumeric() || prev == '_'));
            if starts_raw {
                let mut hashes = 0usize;
                let mut after = &code[i + 1..];
                while after.starts_with('#') {
                    hashes += 1;
                    after = &after[1..];
                }
                raw_end = match (hashes, after.starts_with('"')) {
                    (0, true) => "\"",
                    (1, true) => "\"#",
                    (2, true) => "\"##",
                    _ => "",
                };
                if !raw_end.is_empty() {
                    let prefix_len = 1 + hashes + 1;
                    for _ in 0..prefix_len {
                        out.push(' ');
                    }
                    i += prefix_len;
                    continue;
                }
            }
            if ch == '"' {
                in_string = true;
                out.push(' ');
                i += 1;
                continue;
            }
            out.push(ch);
            i += ch.len_utf8();
        }
        // Pad stripped comment tail with spaces so byte offsets match original.
        for _ in code.len()..line.len() {
            out.push(' ');
        }
    }
    out
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn preceding_ident(masked: &str, dot_pos: usize) -> Option<&str> {
    let bytes = masked.as_bytes();
    let mut end = dot_pos;
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && is_ident_char(bytes[start - 1]) {
        start -= 1;
    }
    if start == end || bytes[start].is_ascii_digit() {
        return None;
    }
    Some(&masked[start..end])
}

fn borrows_same_ident(expr: &str, ident: &str) -> bool {
    const METHODS: &[&str] = &[
        ".read(",
        ".peek(",
        ".write(",
        ".with_mut(",
        ".set(",
        ".try_read(",
        ".try_write(",
        ".try_write_unchecked(",
    ];
    let bytes = expr.as_bytes();
    for (idx, _) in expr.match_indices(ident) {
        let starts_word = idx == 0 || !is_ident_char(bytes[idx - 1]);
        if !starts_word {
            continue;
        }
        let after = expr[idx + ident.len()..].trim_start();
        if METHODS.iter().any(|m| after.starts_with(m)) {
            return true;
        }
    }
    false
}

/// Slice from `start` to the end of the RHS expression of an assignment
/// (stops at `;`, `{`, `}`, unmatched `)` / `]`, or top-level `,`).
fn assignment_rhs(masked: &str, start: usize) -> &str {
    let bytes = masked.as_bytes();
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => paren += 1,
            b')' => {
                if paren == 0 {
                    break;
                }
                paren -= 1;
            }
            b'[' => bracket += 1,
            b']' => {
                if bracket == 0 {
                    break;
                }
                bracket -= 1;
            }
            b';' | b'{' | b'}' if paren == 0 && bracket == 0 => break,
            b',' if paren == 0 && bracket == 0 => break,
            _ => {}
        }
        i += 1;
    }
    &masked[start..i]
}

fn same_statement_signal_self_borrows(root: &Path) -> Vec<Violation> {
    const REASON: &str = "overlapping signal write and read/peek on the same signal in one statement panics with AlreadyBorrowed: use `with_mut` or bind the read in a separate `let` statement";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        let masked = mask_strings_and_comments(text);
        let bytes = masked.as_bytes();

        // Case 1: `*SIG.write() = ... SIG.peek()/read()/write() ...`
        for (dot, _) in masked.match_indices(".write()") {
            let Some(ident) = preceding_ident(&masked, dot) else {
                continue;
            };
            let mut i = dot + ".write()".len();
            // Walk past optional `.field` / `[idx]` accessors before `=`.
            let mut saw_assign = false;
            while i < bytes.len() {
                match bytes[i] {
                    b' ' | b'\t' | b'\r' | b'\n' => i += 1,
                    b'.' => {
                        i += 1;
                        while i < bytes.len() && is_ident_char(bytes[i]) {
                            i += 1;
                        }
                    }
                    b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^'
                        if i + 1 < bytes.len() && bytes[i + 1] == b'=' =>
                    {
                        i += 2;
                        saw_assign = true;
                        break;
                    }
                    b'=' if i + 1 < bytes.len() && bytes[i + 1] != b'=' && bytes[i + 1] != b'>' => {
                        i += 1;
                        saw_assign = true;
                        break;
                    }
                    _ => break,
                }
            }
            if saw_assign {
                let rhs = assignment_rhs(&masked, i);
                if borrows_same_ident(rhs, ident) {
                    found.push(Violation::new(path, line_of(&masked, dot), REASON));
                }
            }
        }

        // Case 2: `SIG.set(... SIG.peek()/read()/write() ...)`
        for (dot, _) in masked.match_indices(".set(") {
            let Some(ident) = preceding_ident(&masked, dot) else {
                continue;
            };
            let open = dot + ".set".len();
            let args = delimited(&masked, open);
            if borrows_same_ident(args, ident) {
                found.push(Violation::new(path, line_of(&masked, dot), REASON));
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn no_same_statement_signal_self_borrow() {
    assert_eq!(
        shown(&same_statement_signal_self_borrows(&src_root())),
        BTreeSet::new(),
        "overlapping signal write and read/peek in the same statement panics with AlreadyBorrowed"
    );
}

// ─── rule 11: no direct `feature = "mobile"` cfgs in Rust source ────────
//
// Shared Android code MUST gate on `feature = "mobile_platform"` so both
// `mobile` (FOSS APK) and `playstore` (Google Play AAB) compile identically.
// Store-divergent code MUST gate on capability flags (`play_services`,
// `android_auto`, `cashu`, `mostro`, `direct_digital_payments`,
// `external_payment_uris`), never on `feature = "mobile"`.

fn direct_mobile_feature_cfgs(root: &Path) -> Vec<Violation> {
    const REASON: &str = "use `feature = \"mobile_platform\"` (shared Android) or a capability flag (`play_services`, `cashu`, `mostro`, `direct_digital_payments`, `external_payment_uris`) instead of `feature = \"mobile\"`";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        let raw_lines: Vec<&str> = text.lines().collect();
        let in_test = test_module_lines(&raw_lines);
        for (i, line) in raw_lines.iter().enumerate() {
            if in_test[i] {
                continue;
            }
            if without_comment(line).contains("feature = \"mobile\"") {
                found.push(Violation::new(path, i + 1, REASON));
            }
        }
    }
    found
}

#[test]
fn no_direct_mobile_feature_cfg() {
    assert_eq!(
        shown(&direct_mobile_feature_cfgs(&src_root())),
        BTreeSet::new(),
        "shared Android code must gate on `mobile_platform` or capability flags, never `feature = \"mobile\"`"
    );
}

// ─── rule 12: Android variant feature & flavor boundary invariants ──────
//
// Keep `mobile` (FOSS APK, com.nostr.blue.foss) strictly free of Google Play
// Services and `playstore` (Play AAB, com.nostr.blue) strictly free of Cashu,
// Mostro, in-app digital credit top-ups, and crypto URI intents.

#[test]
fn android_variant_feature_boundaries() {
    let repo_root = src_root()
        .parent()
        .expect("src/ has workspace parent")
        .to_path_buf();
    let cargo_toml =
        std::fs::read_to_string(repo_root.join("Cargo.toml")).expect("read root Cargo.toml");

    // Extract the `[features]` section lines cleanly.
    let features_section = cargo_toml
        .split("[features]")
        .nth(1)
        .and_then(|rest| rest.split("\n[").next())
        .expect("[features] section in Cargo.toml");

    let extract_feature_rhs = |name: &str| -> String {
        let needle = format!("{name} =");
        let start = features_section
            .find(&needle)
            .unwrap_or_else(|| panic!("feature `{name}` missing in Cargo.toml"));
        let rest = &features_section[start + needle.len()..];
        let open = rest.find('[').expect("feature list '['");
        let close = rest[open..].find(']').expect("feature list ']'");
        rest[open..=open + close].to_string()
    };

    let playstore_rhs = extract_feature_rhs("playstore");
    for forbidden in [
        "\"full\"",
        "\"mostro\"",
        "\"cashu\"",
        "\"cashu_native\"",
        "\"scruple\"",
        "\"scruple_native\"",
        "\"bch\"",
        "\"bch_native\"",
        "\"btc\"",
        "\"btc_native\"",
        "\"spark\"",
        "\"spark_native\"",
        "\"direct_digital_payments\"",
        "\"external_payment_uris\"",
    ] {
        assert!(
            !playstore_rhs.contains(forbidden),
            "`playstore` feature in Cargo.toml must not enable {forbidden}: {playstore_rhs}"
        );
    }
    for required in ["\"playstore_verticals\"", "\"play_services\"", "\"android_auto\""] {
        assert!(
            playstore_rhs.contains(required),
            "`playstore` feature in Cargo.toml must enable {required}: {playstore_rhs}"
        );
    }

    let playstore_verticals_rhs = extract_feature_rhs("playstore_verticals");
    for forbidden in [
        "\"mostro\"",
        "\"cashu\"",
        "\"scruple\"",
        "\"bch\"",
        "\"btc\"",
        "\"btc_native\"",
        "\"spark\"",
        "\"spark_native\"",
        "\"direct_digital_payments\"",
        "\"external_payment_uris\"",
    ] {
        assert!(
            !playstore_verticals_rhs.contains(forbidden),
            "`playstore_verticals` must not enable {forbidden}"
        );
    }

    let mobile_rhs = extract_feature_rhs("mobile");
    for forbidden in ["\"play_services\"", "\"android_auto\""] {
        assert!(
            !mobile_rhs.contains(forbidden),
            "`mobile` (FOSS APK) feature must not enable {forbidden}: {mobile_rhs}"
        );
    }
    for required in ["\"full\"", "\"cashu\"", "\"cashu_native\"", "\"scruple_native\"", "\"bch_native\"", "\"btc_native\"", "\"spark_native\""] {
        assert!(
            mobile_rhs.contains(required),
            "`mobile` (FOSS APK) feature must enable {required}: {mobile_rhs}"
        );
    }

    // Verify Gradle dependency flavor isolation.
    let mobile_deps = std::fs::read_to_string(
        repo_root.join("android/flavors/mobile/gradle-deps.txt"),
    )
    .expect("read mobile gradle-deps.txt");
    for forbidden in ["com.google.android.gms", "credentials-play-services", "googleid"] {
        assert!(
            !mobile_deps.contains(forbidden),
            "android/flavors/mobile/gradle-deps.txt must not pull Play Services dep `{forbidden}`"
        );
    }

    // Verify ALL Play Store flavor manifest snippets omit crypto URI schemes.
    let playstore_dir = repo_root.join("android/flavors/playstore");
    if let Ok(entries) = std::fs::read_dir(&playstore_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with("manifest-") && name.ends_with(".xml") && path.is_file() {
                let text = std::fs::read_to_string(&path).unwrap();
                let lower = text.to_ascii_lowercase();
                for forbidden in [
                    "cashu",
                    "bitcoin",
                    "bitcoincash",
                    "lightning",
                    "payto",
                    "scruple",
                    "scash",
                    "scruple-ecash",
                    "spark",
                ] {
                    assert!(
                        !lower.contains(forbidden),
                        "playstore {name} must not declare `{forbidden}`"
                    );
                }
            }
        }
    }
}

#[test]
fn composer_routes_use_semantic_tokens_and_unified_signer_gates() {
    let root = src_root();
    let mut violations = Vec::new();
    for (path, text) in &source(&root) {
        let file_name = path.rsplit('/').next().unwrap_or(path);
        let is_route_dir = path.starts_with("routes/")
            || (path.starts_with("crates/") && path.contains("/src/routes/"));
        let is_composer = (is_route_dir
            && (file_name.ends_with("_new.rs")
                || file_name.starts_with("create_")
                || matches!(
                    file_name,
                    "new.rs"
                        | "create.rs"
                        | "new_post.rs"
                        | "code_import.rs"
                        | "shop_shipping_policy.rs"
                )))
            || matches!(
                path.as_str(),
                "components/pin_board_form.rs"
                    | "crates/shop/src/components/shop_product_form.rs"
                    | "crates/video-live/src/components/video_composer_form.rs"
                    | "crates/code/src/components/code/file_form.rs"
                    | "components/composer/shell.rs"
                    | "crates/shared-ui/src/components/composer/shell.rs"
                    | "crates/shared-ui/src/components/composer/primitives.rs"
                    | "crates/shared-ui/src/components/composer/media_tray.rs"
                    | "crates/shared-ui/src/components/composer/nostr_options.rs"
            );
        if !is_composer {
            continue;
        }
        for (idx, line) in text.lines().enumerate() {
            let code = without_comment(line);
            for forbidden_class in ["bg-gray-300", "bg-red-100", "bg-yellow-100"] {
                if code.contains(forbidden_class) {
                    violations.push(Violation::new(
                        path,
                        idx + 1,
                        "composer uses non-semantic light-palette class (bg-gray-300 / bg-red-100 / bg-yellow-100); use semantic tokens",
                    ));
                }
            }
            if code.contains("auth_store::get_pubkey().is_some()") {
                violations.push(Violation::new(
                    path,
                    idx + 1,
                    "composer gates auth on `auth_store::get_pubkey().is_some()`; use ComposerShell's CLIENT_INITIALIZED + HAS_SIGNER gate",
                ));
            }
        }
    }
    assert_eq!(
        shown(&violations),
        BTreeSet::new(),
        "composer routes must use theme-semantic tokens and unified HAS_SIGNER gates"
    );
}

// ─── rule 13: no GlobalSignal borrow in `if let`/`while let` scrutinee across `.await` ───
//
// In Rust (including Edition 2024), temporaries created in an `if let` or
// `while let` scrutinee (including let-chains) stay alive for the ENTIRE `then`
// block — even when `.clone()` is called on the `ReadableRef`! Holding a
// `GLOBAL.read()`/`peek()`/`write()` guard across `.await` panics deterministically
// with `AlreadyBorrowedError` whenever anything awaited writes the same global.

fn find_scrutinee_block_start(masked: &str, after_kw: usize) -> Option<usize> {
    let bytes = masked.as_bytes();
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut i = after_kw;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => paren += 1,
            b')' => paren = (paren - 1).max(0),
            b'[' => bracket += 1,
            b']' => bracket = (bracket - 1).max(0),
            b'{' if paren == 0 && bracket == 0 => {
                // Skip struct pattern / struct literal `{ ... }` only if immediately
                // preceded by an identifier/path segment (`Foo { .. }`), whereas a
                // block `{` after a scrutinee expression is our `then` body.
                let prev_non_ws = masked[..i].trim_end();
                let is_struct_pat = prev_non_ws
                    .chars()
                    .last()
                    .is_some_and(|c| c.is_ascii_uppercase() || c == ':');
                if !is_struct_pat {
                    return Some(i);
                }
            }
            b';' if paren == 0 && bracket == 0 => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

fn extract_signal_borrow_root(scrutinee: &str, method_pos: usize) -> Option<String> {
    // Walk backward across `.resolve()` / `.field()` chains to capture the root receiver
    // (e.g. `NEST_ROOM` for `NEST_ROOM.resolve().participant_volumes().peek()`, or `ext` for `ext.read()`).
    let prefix = scrutinee[..method_pos].trim_end();
    if let Some(ident) = preceding_ident(scrutinee, method_pos) {
        return Some(ident.to_string());
    }
    // Chained call ending in `)`: walk backward to matching `(` and take the chain root.
    if prefix.ends_with(')') {
        let bytes = prefix.as_bytes();
        let mut depth = 0i32;
        let mut i = bytes.len();
        while i > 0 {
            i -= 1;
            match bytes[i] {
                b')' => depth += 1,
                b'(' => {
                    depth -= 1;
                    if depth == 0 {
                        // Look for the first identifier before `.resolve(` or chained calls.
                        let before = prefix[..i].trim_end();
                        let chain_start = before
                            .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == ':' || c == '(' || c == ')'))
                            .map_or(0, |idx| idx + 1);
                        let chain = before[chain_start..].trim();
                        let first_seg = chain
                            .split('.')
                            .next()
                            .unwrap_or("")
                            .rsplit("::")
                            .next()
                            .unwrap_or("")
                            .trim();
                        if !first_seg.is_empty()
                            && first_seg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                        {
                            return Some(first_seg.to_string());
                        }
                        return None;
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn body_mutates_signal(block_body: &str, ident: &str) -> bool {
    let direct_patterns = [
        format!("{ident}.write("),
        format!("{ident}.try_write("),
        format!("{ident}.set("),
        format!("{ident}.take("),
        format!("{ident}.replace("),
    ];
    if direct_patterns.iter().any(|p| block_body.contains(p.as_str())) {
        return true;
    }
    // Also detect simple alias copies: `let mut alias = ident;` followed by `alias.set(` / `.write(`.
    for line in block_body.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("let mut ")
            && let Some((alias, rhs)) = rest.split_once('=')
        {
            let alias = alias.trim();
            let rhs = rhs.trim().trim_end_matches(';').trim();
            if rhs == ident
                && !alias.is_empty()
                && alias.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                for suffix in [".write(", ".try_write(", ".set(", ".take(", ".replace("] {
                    if block_body.contains(&format!("{alias}{suffix}")) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn strip_nested_closures_and_async_blocks(body: &str) -> String {
    // Strip bodies of `async [move] { ... }` and `[move] |...| { ... }` / `[move] |...| expr`
    // so `.await` inside `spawn(async move { ... })` or `sig.set(...)` inside an RSX
    // `onclick: move |_| sig.set(...)` handler does not false-positive on outer `if let` borrows.
    let bytes = body.as_bytes();
    let mut out = String::with_capacity(body.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let rest = &body[i..];
        // 1. `async {` or `async move {`
        if rest.starts_with("async")
            && (i == 0 || !is_ident_char(bytes[i - 1]))
            && rest.as_bytes().get(5).is_some_and(|b| b.is_ascii_whitespace())
        {
            let mut j = i + 5;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if body[j..].starts_with("move")
                && bytes
                    .get(j + 4)
                    .is_some_and(|b| b.is_ascii_whitespace() || *b == b'{')
            {
                j += 4;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
            }
            if j < bytes.len() && bytes[j] == b'{' {
                let block = delimited(body, j);
                i = j + block.len();
                out.push(' ');
                continue;
            }
        }
        // 2. Closure `[move] |params|`
        let is_move_closure = rest.starts_with("move")
            && (i == 0 || !is_ident_char(bytes[i - 1]))
            && rest.as_bytes().get(4).is_some_and(|b| b.is_ascii_whitespace() || *b == b'|');
        let pipe_start = if is_move_closure {
            let mut j = i + 4;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'|' {
                Some(j)
            } else {
                None
            }
        } else if bytes[i] == b'|' && bytes.get(i + 1) != Some(&b'|') && (i == 0 || bytes[i - 1] != b'|') {
            // Heuristic: treat single `|` as closure start when preceded by whitespace, `(`, `,`, `:`, `=`, `{`, `=>`
            let prev = body[..i].trim_end().as_bytes().last().copied();
            if matches!(prev, None | Some(b'(' | b',' | b':' | b'=' | b'{' | b'>')) {
                Some(i)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(p_start) = pipe_start
            && let Some(rel_end) = body[p_start + 1..].find('|')
        {
            let mut j = p_start + 1 + rel_end + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            // Optional return type `-> Type`
            if body[j..].starts_with("->") {
                j += 2;
                while j < bytes.len() && bytes[j] != b'{' {
                    j += 1;
                }
            }
            if j < bytes.len() && bytes[j] == b'{' {
                let block = delimited(body, j);
                i = j + block.len();
                out.push(' ');
                continue;
            }
            // Expression closure (e.g. `onclick: move |_| sig.set(None),`): skip to balanced `,` / `)` / `;` / `}`
            let mut paren = 0i32;
            let mut bracket = 0i32;
            let mut brace = 0i32;
            while j < bytes.len() {
                match bytes[j] {
                    b'(' => paren += 1,
                    b')' if paren > 0 => paren -= 1,
                    b'[' => bracket += 1,
                    b']' if bracket > 0 => bracket -= 1,
                    b'{' => brace += 1,
                    b'}' if brace > 0 => brace -= 1,
                    b',' | b')' | b';' | b'}' if paren == 0 && bracket == 0 && brace == 0 => break,
                    _ => {}
                }
                j += 1;
            }
            i = j;
            out.push(' ');
            continue;
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn global_signal_if_let_scrutinee_borrows_across_await(root: &Path) -> Vec<Violation> {
    const REASON_AWAIT: &str = "temporaries in `if let` / `while let` scrutinees outlive `.await` in the block and panic with AlreadyBorrowed; bind `let val = sig.read().clone();` (or `sig.take()`) in a separate statement first";
    const REASON_MUT: &str = "temporaries in `if let` / `while let` scrutinees stay borrowed across `.write()`/`.set()` on the same signal in Rust Edition 2024 and panic with AlreadyBorrowed; bind or `.take()` in a separate statement first";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        let masked = mask_strings_and_comments(text);
        let bytes = masked.as_bytes();
        for kw in ["if let ", "while let "] {
            for (pos, _) in masked.match_indices(kw) {
                let starts_word = pos == 0 || !is_ident_char(bytes[pos - 1]);
                if !starts_word {
                    continue;
                }
                let Some(block_open) = find_scrutinee_block_start(&masked, pos + kw.len()) else {
                    continue;
                };
                let scrutinee = &masked[pos + kw.len()..block_open];
                let mut borrowed_idents: Vec<String> = Vec::new();
                for method in [".read()", ".peek()", ".write()", ".try_read()", ".try_write()"] {
                    for (m_pos, _) in scrutinee.match_indices(method) {
                        if let Some(root_ident) = extract_signal_borrow_root(scrutinee, m_pos) {
                            borrowed_idents.push(root_ident);
                        }
                    }
                }
                if borrowed_idents.is_empty() {
                    continue;
                }
                let raw_block_body = delimited(&masked, block_open);
                let sync_body = strip_nested_closures_and_async_blocks(raw_block_body);
                if sync_body.contains(".await") {
                    found.push(Violation::new(path, line_of(&masked, pos), REASON_AWAIT));
                } else if borrowed_idents
                    .iter()
                    .any(|ident| body_mutates_signal(&sync_body, ident))
                {
                    found.push(Violation::new(path, line_of(&masked, pos), REASON_MUT));
                }
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn no_global_signal_borrow_across_await_in_if_let() {
    assert_eq!(
        shown(&global_signal_if_let_scrutinee_borrows_across_await(&src_root())),
        BTreeSet::new(),
        "`if let` / `while let` scrutinee borrows a GlobalSignal across `.await` (AlreadyBorrowed panic risk)"
    );
}

// ─── rule 14: no legacy concrete gray/slate/zinc surface or text classes ─
//
// Surfaces, borders, and body typography must use semantic Tailwind tokens
// (`bg-background`, `bg-card`, `bg-muted`, `border-border`, `text-foreground`,
// `text-muted-foreground`) so all 4 themes (Light, Dark, Dim, Midnight) stay
// consistent. `bg-white` is intentionally NOT banned wholesale so toggle
// thumbs, QR quiet zones, and `bg-white/XX` media overlays never false-positive.

const LEGACY_SURFACE_CLASSES: &[&str] = &[
    "dark:bg-gray-800",
    "dark:bg-gray-900",
    "bg-gray-50",
    "bg-gray-100",
    "text-gray-900",
    "border-gray-200",
    "border-gray-700",
    "dark:bg-slate-800",
    "dark:bg-zinc-800",
];

fn contains_class_token(code: &str, token: &str) -> bool {
    let bytes = code.as_bytes();
    for (idx, _) in code.match_indices(token) {
        let before_ok = idx == 0
            || !matches!(bytes[idx - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_');
        let end = idx + token.len();
        let after_ok = end >= bytes.len()
            || !matches!(bytes[end], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_');
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

fn legacy_surface_or_text_classes(root: &Path) -> Vec<Violation> {
    const REASON: &str = "legacy concrete gray/slate/zinc surface or text class: use semantic tokens (bg-card, bg-muted, border-border, text-foreground, text-muted-foreground)";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        let raw_lines: Vec<&str> = text.lines().collect();
        let in_test = test_module_lines(&raw_lines);
        for (i, line) in raw_lines.iter().enumerate() {
            if in_test[i] {
                continue;
            }
            let code = without_comment(line);
            if LEGACY_SURFACE_CLASSES
                .iter()
                .any(|cls| contains_class_token(code, cls))
            {
                found.push(Violation::new(path, i + 1, REASON));
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn no_legacy_surface_or_text_classes() {
    assert_eq!(
        shown(&legacy_surface_or_text_classes(&src_root())),
        BTreeSet::new(),
        "use semantic design-system tokens instead of hardcoded gray/slate/zinc surface or text classes"
    );
}

// ─── rule 15: no ungated external payment URI hrefs (Play Store policy) ──
//
// `lightning:`, `bitcoin:`, `cashu:`, `payto:`, `scruple:`, `scash:`, and
// `bitcoincash:` deep-link `href`s must be gated behind
// `#[cfg(feature = "external_payment_uris")]` so Google Play builds stay
// strictly NWC + QR/copy only.

const PAYMENT_URI_SCHEMES: &[&str] = &[
    "lightning:",
    "bitcoin:",
    "cashu:",
    "payto:",
    "scruple:",
    "scash:",
    "scruple-ecash:",
    "bitcoincash:",
    "spark:",
];

fn is_external_payment_uri_cfg_attr(attr: &str) -> bool {
    let trimmed = attr.trim();
    trimmed.starts_with("#[cfg(")
        && trimmed.contains("feature = \"external_payment_uris\"")
        && !trimmed.contains("not(feature = \"external_payment_uris\")")
}

fn external_payment_uri_cfg_lines(lines: &[&str]) -> Vec<bool> {
    cfg_item_lines(lines, is_external_payment_uri_cfg_attr)
}

fn ungated_external_payment_uri_hrefs(root: &Path) -> Vec<Violation> {
    const REASON: &str = "external payment URI href or `open_payment_uri(` (`lightning:`/`bitcoin:`/`cashu:`/`payto:`/`scruple:`/`scash:`/`scruple-ecash:`/`bitcoincash:`/`spark:`) outside `#[cfg(feature = \"external_payment_uris\")]`";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        let raw_lines: Vec<&str> = text.lines().collect();
        let in_test = test_module_lines(&raw_lines);
        let in_cfg = external_payment_uri_cfg_lines(&raw_lines);
        for (i, line) in raw_lines.iter().enumerate() {
            if in_test[i] || in_cfg[i] {
                continue;
            }
            let code = without_comment(line);
            if code.contains("href:") {
                let window_end = (i + 3).min(raw_lines.len());
                let window = raw_lines[i..window_end]
                    .iter()
                    .map(|l| without_comment(l))
                    .collect::<Vec<_>>()
                    .join(" ");
                if PAYMENT_URI_SCHEMES.iter().any(|scheme| window.contains(scheme)) {
                    found.push(Violation::new(path, i + 1, REASON));
                    continue;
                }
            }
            if code.contains("open_payment_uri(") && !code.contains("fn open_payment_uri") {
                found.push(Violation::new(path, i + 1, REASON));
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn no_ungated_external_payment_uri_hrefs() {
    assert_eq!(
        shown(&ungated_external_payment_uri_hrefs(&src_root())),
        BTreeSet::new(),
        "external payment URI hrefs must be gated behind `#[cfg(feature = \"external_payment_uris\")]`"
    );
}

#[test]
fn flags_ungated_scruple_ecash_uri_href_outside_external_payment_uris() {
    let dir = std::env::temp_dir().join(format!(
        "nostrblue_hygiene_scruple_ecash_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sample = dir.join("sample.rs");
    std::fs::write(
        &sample,
        r#"
fn bad() {
    let _ = rsx! { a { href: "scruple-ecash:pay?fed=abcd", "Pay" } };
}
#[cfg(feature = "external_payment_uris")]
fn good() {
    let _ = rsx! { a { href: "scruple-ecash:pay?fed=abcd", "Pay" } };
}
"#,
    )
    .unwrap();
    let found = ungated_external_payment_uri_hrefs(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(found.len(), 1, "expected exactly 1 violation, got {found:?}");
    assert_eq!(found[0].line, 3);
}

#[test]
fn cfg_item_scanner_stops_at_semicolon_for_external_payment_uris_and_cfg_test() {
    let dir = std::env::temp_dir().join(format!(
        "nostrblue_hygiene_cfg_semicolon_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 1. `#[cfg(feature = "external_payment_uris")] use ...;` must NOT swallow
    //    the following ungated `fn bad()` containing a `lightning:` href.
    let pay_sample = dir.join("pay_semicolon.rs");
    std::fs::write(
        &pay_sample,
        r#"#[cfg(feature = "external_payment_uris")]
use foo::bar;

fn bad_after_use() {
    let _ = rsx! { a { href: "lightning:alice@example.com", "Pay" } };
}

#[cfg(feature = "external_payment_uris")]
fn good_with_semicolon_in_string() {
    let _sep = "a;b";
    let _ = rsx! { a { href: "lightning:ok@example.com", "Pay" } };
}

#[cfg(feature = "external_payment_uris")]
let good_if_else = if ";" != "" {
    rsx! { a { href: "lightning:branch1@example.com", "Pay" } }
} else {
    rsx! { a { href: "bitcoin:bc1qexample", "Pay" } }
};

fn bad_after_if_else() {
    let _ = rsx! { a { href: "bitcoin:bc1qungated", "Pay" } };
}
"#,
    )
    .unwrap();
    let pay_found = ungated_external_payment_uri_hrefs(&dir);
    let pay_lines: Vec<usize> = pay_found.iter().map(|v| v.line).collect();
    assert_eq!(
        pay_lines,
        vec![5, 22],
        "expected ungated hrefs on lines 5 and 22 only, got {pay_found:?}"
    );

    // 2. `#[cfg(test)] use ...;`, `#[cfg(test)] let ...;`, and struct-field
    //    `#[cfg(test)] field: T,` must NOT swallow subsequent production lines,
    //    while multi-line `#[cfg(all(test, ...))] mod tests { ... }` IS skipped.
    let test_sample = dir.join("test_semicolon.rs");
    std::fs::write(
        &test_sample,
        r#"#[cfg(test)]
use foo::bar;

fn prod_after_cfg_test_use() {
    let _ = "fixed inset-0";
}

struct Holder {
    #[cfg(test)]
    stamp: Signal<u64>,
}

fn prod_after_cfg_test_field() {
    let _ = "fixed inset-0";
}

#[cfg(all(
    test,
    feature = "desktop"
))]
mod nested_tests {
    fn ok_in_test() {
        let _ = "fixed inset-0";
    }
}

fn prod_after_multiline_cfg_test_mod() {
    let _ = "fixed inset-0";
}
"#,
    )
    .unwrap();
    let overlay_found = raw_fixed_inset_overlays(&dir);
    let overlay_lines: Vec<usize> = overlay_found
        .iter()
        .filter(|v| v.path == "test_semicolon.rs")
        .map(|v| v.line)
        .collect();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        overlay_lines,
        vec![5, 14, 28],
        "expected production violations on lines 5, 14, and 28 only, got {overlay_found:?}"
    );
}

// ─── rule 16: every ComposerShell route is registered in Route::is_composer ──
//
// `Layout` suppresses the mobile shell header for routes where
// `Route::is_composer()` returns `true`. Any route component rendering
// `ComposerShell` that is omitted from `Route::is_composer()` renders a double
// mobile header.

fn extract_is_composer_body(route_enum_text: &str) -> Option<&str> {
    let fn_pos = route_enum_text.find("pub fn is_composer(")?;
    let brace_rel = route_enum_text[fn_pos..].find('{')?;
    Some(delimited(route_enum_text, fn_pos + brace_rel))
}

fn route_variant_mentioned(is_composer_body: &str, variant: &str) -> bool {
    let needle = format!("Route::{variant}");
    let bytes = is_composer_body.as_bytes();
    for (idx, _) in is_composer_body.match_indices(&needle) {
        let end = idx + needle.len();
        if end >= bytes.len() || !is_ident_char(bytes[end]) {
            return true;
        }
    }
    false
}

fn composer_shell_routes_missing_from_is_composer(root: &Path) -> Vec<Violation> {
    const REASON: &str = "route component renders `ComposerShell` but is missing from `Route::is_composer()` in `src/routes/route_enum.rs`";
    let all = source(root);
    let Some((_, route_enum_text)) = all.iter().find(|(p, _)| p == "routes/route_enum.rs") else {
        return Vec::new();
    };
    let Some(is_composer_body) = extract_is_composer_body(route_enum_text) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for (path, text) in &all {
        let is_route_file = path.starts_with("routes/")
            || (path.starts_with("crates/") && path.contains("/src/routes/"));
        if !is_route_file || path == "routes/route_enum.rs" {
            continue;
        }
        let masked = mask_strings_and_comments(text);
        let mbytes = masked.as_bytes();
        let mut cursor = 0usize;
        while let Some(rel) = masked[cursor..].find("#[component]") {
            let attr_at = cursor + rel;
            cursor = attr_at + "#[component]".len();
            // Skip whitespace and any stacked attributes (`#[cfg(...)]`, `#[allow(...)]`, etc.).
            let mut scan = cursor;
            while scan < mbytes.len() {
                if mbytes[scan].is_ascii_whitespace() {
                    scan += 1;
                } else if masked[scan..].starts_with("#[") {
                    let mut bdepth = 0i32;
                    while scan < mbytes.len() {
                        match mbytes[scan] {
                            b'[' => bdepth += 1,
                            b']' => {
                                bdepth -= 1;
                                if bdepth <= 0 {
                                    scan += 1;
                                    break;
                                }
                            }
                            _ => {}
                        }
                        scan += 1;
                    }
                } else {
                    break;
                }
            }
            let Some(after_pub_fn) = masked[scan..].strip_prefix("pub fn ") else {
                continue;
            };
            let fn_name: String = after_pub_fn
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if fn_name.is_empty() {
                continue;
            }
            let fn_name_offset = masked.len() - after_pub_fn.len();
            let Some(open_paren_rel) = after_pub_fn.find('(') else {
                continue;
            };
            let paren_pos = fn_name_offset + open_paren_rel;
            let params_len = delimited(&masked, paren_pos).len();
            let after_params = (paren_pos + 1 + params_len + 1).min(masked.len());
            let Some(open_brace_rel) = masked[after_params..].find('{') else {
                continue;
            };
            let body = delimited(&masked, after_params + open_brace_rel);
            if contains_ident(body, "ComposerShell")
                && !route_variant_mentioned(is_composer_body, &fn_name)
            {
                found.push(Violation::new(path, line_of(&masked, fn_name_offset), REASON));
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn every_composer_shell_route_is_in_is_composer() {
    assert_eq!(
        shown(&composer_shell_routes_missing_from_is_composer(&src_root())),
        BTreeSet::new(),
        "every route component using ComposerShell must be listed in Route::is_composer()"
    );
}

// ─── rule 17: no file-level `#![allow(dead_code)]` / `#![allow(unused_imports)]` ─
//
// Blanket crate- or module-level `#![allow(dead_code)]` and
// `#![allow(unused_imports)]` directives silence rustc across entire subsystems
// and hide abandoned code and stale re-exports. Use narrow item-level
// `#[cfg(...)]` or reason-documented `#[cfg_attr(..., allow(dead_code))]`
// instead.

fn contains_ident_token(haystack: &str, token: &str) -> bool {
    let bytes = haystack.as_bytes();
    for (idx, _) in haystack.match_indices(token) {
        let before_ok = idx == 0 || !is_ident_char(bytes[idx - 1]);
        let end = idx + token.len();
        let after_ok = end >= bytes.len() || !is_ident_char(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

fn file_level_dead_code_or_unused_imports_allows(root: &Path) -> Vec<Violation> {
    const REASON: &str = "file-level `#![allow(dead_code)]` / `#![allow(unused_imports)]` blanket hides dead code; remove unused items or use narrow item-level cfg gates";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        for (i, line) in text.lines().enumerate() {
            let trimmed = without_comment(line).trim_start();
            if trimmed.starts_with("#![allow(")
                && (contains_ident_token(trimmed, "dead_code")
                    || contains_ident_token(trimmed, "unused_imports"))
            {
                found.push(Violation::new(path, i + 1, REASON));
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn no_file_level_allow_dead_code_or_unused_imports() {
    assert_eq!(
        shown(&file_level_dead_code_or_unused_imports_allows(&src_root())),
        BTreeSet::new(),
        "file-level `#![allow(dead_code)]` and `#![allow(unused_imports)]` blankets are forbidden in src/ and crates/"
    );
}

// ─── rule 18: no uncompiled orphan `.rs` files ──────────────────────────
//
// A `.rs` file sitting on disk without a matching `mod` declaration from
// `src/main.rs` or a workspace crate's `src/lib.rs` is invisible to rustc and
// clippy. Walk `mod <ident>;` (and `#[path = "..."]`) declarations from each
// crate root and ensure every `.rs` file in the tree is wired in.

fn parse_mod_decl(code: &str) -> Option<&str> {
    let trimmed = code.trim();
    let rest = if let Some(r) = trimmed.strip_prefix("pub") {
        let r = r.trim_start();
        if let Some(after_paren) = r.strip_prefix('(') {
            let close = after_paren.find(')')?;
            after_paren[close + 1..].trim_start()
        } else if trimmed.starts_with("pub ") {
            r
        } else {
            return None;
        }
    } else {
        trimmed
    };
    let after_mod = rest.strip_prefix("mod ")?.trim_start();
    let name = after_mod.strip_suffix(';')?.trim_end();
    if !name.is_empty() && name.bytes().all(is_ident_char) && !name.as_bytes()[0].is_ascii_digit() {
        Some(name)
    } else {
        None
    }
}

fn parse_path_attr(code: &str) -> Option<&str> {
    let trimmed = code.trim();
    let rest = trimmed.strip_prefix("#[path")?.trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    first_string_literal(rest)
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn join_rel(dir: &str, child: &str) -> String {
    if dir.is_empty() {
        child.to_string()
    } else {
        format!("{dir}/{child}")
    }
}

fn uncompiled_orphan_rs_files(root: &Path) -> Vec<Violation> {
    const REASON: &str = "uncompiled orphan `.rs` file not reachable via `mod` declarations from its crate root (`src/main.rs` or `crates/*/src/lib.rs`)";
    let all = source(root);
    let file_map: std::collections::HashMap<&str, &str> =
        all.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect();

    // Identify crate roots: `main.rs` / `lib.rs` at the scan root plus every `crates/<name>/src/lib.rs`.
    let mut entry_roots: Vec<(&str, &str)> = Vec::new();
    for (path, _) in &all {
        if path == "main.rs" || path == "lib.rs" {
            entry_roots.push(("", path.as_str()));
        } else if path.starts_with("crates/") && path.ends_with("/src/lib.rs") {
            let prefix = dir_of(path);
            entry_roots.push((prefix, path.as_str()));
        }
    }

    let mut reachable: BTreeSet<String> = BTreeSet::new();
    for (_, entry) in &entry_roots {
        let mut stack: Vec<String> = vec![(*entry).to_string()];
        while let Some(cur) = stack.pop() {
            if !reachable.insert(cur.clone()) {
                continue;
            }
            let Some(&text) = file_map.get(cur.as_str()) else {
                continue;
            };
            let is_mod_root = cur == *entry || cur == "mod.rs" || cur.ends_with("/mod.rs");
            let cur_dir = dir_of(&cur);
            let stem = cur
                .rsplit('/')
                .next()
                .unwrap_or(&cur)
                .strip_suffix(".rs")
                .unwrap_or(&cur);
            let child_dir = if is_mod_root {
                cur_dir.to_string()
            } else {
                join_rel(cur_dir, stem)
            };

            let mut pending_path: Option<String> = None;
            for line in text.lines() {
                let code = without_comment(line).trim();
                if let Some(p) = parse_path_attr(code) {
                    pending_path = Some(p.to_string());
                    continue;
                }
                if let Some(name) = parse_mod_decl(code) {
                    if let Some(custom) = pending_path.take() {
                        let cand = join_rel(cur_dir, &custom);
                        if file_map.contains_key(cand.as_str()) {
                            stack.push(cand);
                        }
                    } else {
                        let file_cand = join_rel(&child_dir, &format!("{name}.rs"));
                        let dir_cand = join_rel(&child_dir, &format!("{name}/mod.rs"));
                        if file_map.contains_key(file_cand.as_str()) {
                            stack.push(file_cand);
                        }
                        if file_map.contains_key(dir_cand.as_str()) {
                            stack.push(dir_cand);
                        }
                    }
                } else if !code.is_empty() && !code.starts_with("#[") {
                    pending_path = None;
                }
            }
        }
    }

    let mut found = Vec::new();
    for (path, _) in &all {
        let in_checked_tree = entry_roots.iter().any(|(prefix, _)| {
            if prefix.is_empty() {
                !path.starts_with("crates/")
            } else {
                path.starts_with(&format!("{prefix}/"))
            }
        });
        if in_checked_tree && !reachable.contains(path) {
            found.push(Violation::new(path, 1, REASON));
        }
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn no_uncompiled_orphan_rs_files() {
    assert_eq!(
        shown(&uncompiled_orphan_rs_files(&src_root())),
        BTreeSet::new(),
        "every `.rs` file under src/ and crates/*/src/ must be wired into its crate module tree"
    );
}

// ─── rule 19: no dead Dioxus `#[component]` definitions ─────────────────
//
// Dioxus 0.7's `#[component]` proc-macro generates `completion_hints` /
// `#[allow(dead_code)]` scaffolding that hides unused inline-prop components
// from `rustc`'s `dead_code` lint. Verify every `#[component]` under
// `src/components/`, `crates/icons/src/`, and `crates/ui/src/` is referenced
// outside `use` statements and its own signature (accounting for `as Alias`
// re-exports such as `CodeProfileViewer as CodeUserProfile`).

fn extract_ident_tokens(text: &str) -> impl Iterator<Item = &str> {
    let bytes = text.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < bytes.len() {
            if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
                let start = i;
                i += 1;
                while i < bytes.len() && is_ident_char(bytes[i]) {
                    i += 1;
                }
                return Some(&text[start..i]);
            }
            i += 1;
        }
        None
    })
}

fn dead_components(root: &Path) -> Vec<Violation> {
    const REASON: &str = "dead `#[component]` with zero usages outside `use` statements and its own signature (Dioxus proc-macro hides these from rustc `dead_code`)";
    let all = source(root);

    // 1. Single linear scan: record every identifier occurrence outside `use`
    //    statements as `(file_idx, 1-based line)`, plus `Orig as Alias` imports.
    let mut refs: std::collections::HashMap<String, Vec<(usize, usize)>> =
        std::collections::HashMap::new();
    let mut aliases: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();

    for (file_idx, (_, text)) in all.iter().enumerate() {
        let masked = mask_strings_and_comments(text);
        let mut in_use = false;
        let mut use_buf = String::new();
        for (line_idx, line) in masked.split('\n').enumerate() {
            let trimmed = line.trim();
            let starts_use = !in_use
                && (trimmed.starts_with("use ")
                    || trimmed.starts_with("pub use ")
                    || trimmed.starts_with("pub(crate) use ")
                    || trimmed.starts_with("pub(super) use "));
            if starts_use || in_use {
                use_buf.push(' ');
                use_buf.push_str(trimmed);
                if trimmed.contains(';') {
                    in_use = false;
                    // Capture `OrigName as AliasName` inside use statements.
                    let tokens: Vec<&str> = extract_ident_tokens(&use_buf).collect();
                    for w in tokens.windows(3) {
                        if w[1] == "as"
                            && w[0].starts_with(|c: char| c.is_ascii_uppercase())
                            && w[2].starts_with(|c: char| c.is_ascii_uppercase())
                        {
                            aliases
                                .entry(w[0].to_string())
                                .or_default()
                                .push(w[2].to_string());
                        }
                    }
                    use_buf.clear();
                } else {
                    in_use = true;
                }
                continue;
            }
            for tok in extract_ident_tokens(line) {
                if tok.starts_with(|c: char| c.is_ascii_uppercase()) {
                    refs.entry(tok.to_string())
                        .or_default()
                        .push((file_idx, line_idx + 1));
                }
            }
        }
    }

    // 2. Collect `#[component]` definitions under components/ and crates/*/src/.
    let mut found = Vec::new();
    for (file_idx, (path, text)) in all.iter().enumerate() {
        let in_scope = path.starts_with("components/") || path.starts_with("crates/");
        if !in_scope {
            continue;
        }
        let raw_lines: Vec<&str> = text.lines().collect();
        let in_test = test_module_lines(&raw_lines);
        let mut i = 0;
        while i < raw_lines.len() {
            if in_test[i] {
                i += 1;
                continue;
            }
            let code = without_comment(raw_lines[i]).trim_start();
            if !code.starts_with("#[component]") {
                i += 1;
                continue;
            }
            // Look ahead past doc comments / cfg attributes for `fn Name`.
            for (j, line) in raw_lines
                .iter()
                .enumerate()
                .take((i + 12).min(raw_lines.len()))
                .skip(i + 1)
            {
                if in_test[j] {
                    break;
                }
                let fn_code = without_comment(line);
                if let Some(pos) = fn_code.find("fn ") {
                    let starts_word = pos == 0 || !is_ident_char(fn_code.as_bytes()[pos - 1]);
                    if !starts_word {
                        continue;
                    }
                    let name: String = fn_code[pos + 3..]
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if name.starts_with(|c: char| c.is_ascii_uppercase()) {
                        let def_line = j + 1;
                        let direct_used = refs.get(&name).is_some_and(|occ| {
                            occ.iter()
                                .any(|&(f, ln)| f != file_idx || ln != def_line)
                        });
                        let alias_used = !direct_used
                            && aliases.get(&name).is_some_and(|als| {
                                als.iter().any(|al| {
                                    refs.get(al).is_some_and(|occ| !occ.is_empty())
                                })
                            });
                        if !direct_used && !alias_used {
                            found.push(Violation::new(path, def_line, REASON));
                        }
                    }
                    break;
                }
            }
            i += 1;
        }
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn no_dead_components() {
    assert_eq!(
        shown(&dead_components(&src_root())),
        BTreeSet::new(),
        "every `#[component]` under src/components/ and crates/*/src/ must be referenced"
    );
}

// ─── rule 17: no HashMap/BTreeMap/LruCache inside GlobalSignal ──────────
//
// Storing a map directly inside a `GlobalSignal` triggers O(N) reactive fan-out
// on every key insertion/update and defeats per-key subscriptions. Use
// `GlobalEntityStore<K, V>` for per-key reactive maps, `GlobalStore<T>` or
// `GlobalSignal<Arc<Vec<...>>>` for whole-table UI state, or
// `LazyLock<RwLock<...>>` for non-reactive internal caches.

fn maps_in_global_signals(root: &Path) -> Vec<Violation> {
    const REASON: &str = "map/LRU inside GlobalSignal: use GlobalEntityStore, GlobalStore, GlobalSignal<Arc<Vec<...>>>, or LazyLock<RwLock<...>>";
    let mut found = Vec::new();
    for (path, text) in source(root) {
        let raw_lines: Vec<&str> = text.lines().collect();
        let in_test = test_module_lines(&raw_lines);
        for (idx, line) in raw_lines.iter().enumerate() {
            if in_test[idx] {
                continue;
            }
            let code = without_comment(line);
            if !code.contains("GlobalSignal<") {
                continue;
            }
            // Look across the declaration line plus up to 2 continuation lines
            // for multiline `GlobalSignal<\n    HashMap<...>,\n>` declarations.
            let mut window = code.to_string();
            for next_line in raw_lines.iter().skip(idx + 1).take(2) {
                window.push(' ');
                window.push_str(without_comment(next_line));
            }
            if let Some(after) = window.split_once("GlobalSignal<").map(|(_, rest)| rest) {
                let type_slice = after.split('=').next().unwrap_or(after);
                if type_slice.contains("HashMap<")
                    || type_slice.contains("BTreeMap<")
                    || type_slice.contains("LruCache<")
                {
                    found.push(Violation::new(&path, idx + 1, REASON));
                }
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn no_map_in_global_signal() {
    assert_eq!(
        shown(&maps_in_global_signals(&src_root())),
        BTreeSet::new(),
        "GlobalSignal must not wrap HashMap, BTreeMap, or LruCache directly"
    );
}

// ─── rule 18: Dioxus 0.8-readiness guardrails ───────────────────────────
//
// Keep the codebase free of Dioxus 0.7-only paths and APIs that are removed
// or tightened in Dioxus 0.8:
// - `dioxus_core::` / `dioxus::dioxus_core::` / direct `dioxus-core` Cargo deps
//   (`dioxus-core` becomes a facade over `dioxus-vdom` in 0.8; use `dioxus::core::*`).
// - `ImageData` / `ImageEvent` / `HasImageData` / `SerializedImageData` /
//   `.load_error()` (renamed to `LoadData` and `load_error` removed), `onmount:`
//   alias (use `onmounted:`), `"DIOXUS_*"` env vars (renamed to `DX_*`), and
//   top-level `Portal` Rust declarations (collides with `dioxus::prelude::Portal`).
// - Non-`pub` fields inside `pub` `#[derive(Store)]` structs (0.8 seals field
//   lenses via visibility witness types, breaking cross-crate access).

/// Strip normal `"..."` and raw `r#"..."#` string literal contents from a
/// single code line (already comment-stripped), replacing literal bodies with
/// spaces so identifier scans ignore string text.
fn strip_string_literals(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    let mut i = 0;
    let bytes = code.as_bytes();
    while i < bytes.len() {
        let rest = &code[i..];
        let starts_raw = bytes[i] == b'r'
            && rest[1..].starts_with(['"', '#'])
            && (i == 0 || !is_ident_char(bytes[i - 1]));
        if starts_raw {
            let mut hashes = 0usize;
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'"' {
                let end_pat = format!("\"{}", "#".repeat(hashes));
                if let Some(rel_end) = code[j + 1..].find(&end_pat) {
                    let next = j + 1 + rel_end + end_pat.len();
                    for _ in i..next {
                        out.push(' ');
                    }
                    i = next;
                    continue;
                }
                // Unclosed raw string on this line: mask the remainder.
                for _ in i..bytes.len() {
                    out.push(' ');
                }
                break;
            }
        }
        if bytes[i] == b'"' {
            out.push(' ');
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    out.push(' ');
                    out.push(' ');
                    i += 2;
                    continue;
                }
                let ch = code[i..].chars().next().unwrap();
                out.push(' ');
                i += ch.len_utf8();
                if ch == '"' {
                    break;
                }
            }
            continue;
        }
        let ch = code[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Whether `haystack` contains `ident` bounded on both sides by non-identifier bytes.
fn contains_ident(haystack: &str, ident: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(ident) {
        let at = start + rel;
        let end = at + ident.len();
        let left_ok = at == 0 || !is_ident_char(bytes[at - 1]);
        let right_ok = end == bytes.len() || !is_ident_char(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        start = at + 1;
    }
    false
}

fn direct_dioxus_core_references(root: &Path) -> Vec<Violation> {
    const REASON: &str = "use `dioxus::core::*` instead of `dioxus_core` (becomes a facade over `dioxus-vdom` in Dioxus 0.8)";
    let mut found = Vec::new();
    for (path, text) in source(root) {
        for (idx, line) in text.lines().enumerate() {
            let code = strip_string_literals(without_comment(line));
            if contains_ident(&code, "dioxus_core") {
                found.push(Violation::new(&path, idx + 1, REASON));
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

fn removed_dioxus_08_apis(root: &Path) -> Vec<Violation> {
    const REASON_IMAGE: &str = "Dioxus 0.8 renames `ImageData` to `LoadData` and removes `load_error()`; omit explicit `Event<ImageData>` annotations";
    const REASON_ONMOUNT: &str = "Dioxus 0.8 removes the `onmount` alias; use `onmounted:`";
    const REASON_ENV: &str = "Dioxus 0.8 renames `DIOXUS_*` env vars to `DX_*`";
    const REASON_PORTAL: &str = "Dioxus 0.8 exports `Portal` in `dioxus::prelude::*`; avoid declaring a colliding Rust item named `Portal`";

    let mut found = Vec::new();
    for (path, text) in source(root) {
        for (idx, line) in text.lines().enumerate() {
            let raw_code = without_comment(line);
            let code = strip_string_literals(raw_code);
            let line_no = idx + 1;

            if contains_ident(&code, "ImageData")
                || contains_ident(&code, "ImageEvent")
                || contains_ident(&code, "HasImageData")
                || contains_ident(&code, "SerializedImageData")
                || code.contains(".load_error(")
            {
                found.push(Violation::new(&path, line_no, REASON_IMAGE));
                continue;
            }

            if let Some(pos) = code.find("onmount:") {
                let left_ok = pos == 0 || !is_ident_char(code.as_bytes()[pos - 1]);
                if left_ok {
                    found.push(Violation::new(&path, line_no, REASON_ONMOUNT));
                    continue;
                }
            }

            if raw_code.contains("\"DIOXUS_") {
                found.push(Violation::new(&path, line_no, REASON_ENV));
                continue;
            }

            for kw in ["struct Portal", "enum Portal", "fn Portal", "type Portal"] {
                if let Some(pos) = code.find(kw) {
                    let end = pos + kw.len();
                    let left_ok = pos == 0 || !is_ident_char(code.as_bytes()[pos - 1]);
                    let right_ok = end == code.len() || !is_ident_char(code.as_bytes()[end]);
                    if left_ok && right_ok {
                        found.push(Violation::new(&path, line_no, REASON_PORTAL));
                        break;
                    }
                }
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

fn private_fields_in_pub_store_derives(root: &Path) -> Vec<Violation> {
    const REASON: &str = "non-`pub` field in a `pub` `#[derive(Store)]` struct: Dioxus 0.8 enforces field visibility with witness types";
    let mut found = Vec::new();
    for (path, text) in source(root) {
        let lines: Vec<&str> = text.lines().collect();
        let mut i = 0;
        while i < lines.len() {
            let code = without_comment(lines[i]).trim();
            let is_store_derive = code.starts_with("#[derive(") && contains_ident(code, "Store");
            if !is_store_derive {
                i += 1;
                continue;
            }
            // Scan forward past attributes to the item header.
            let mut j = i + 1;
            while j < lines.len() {
                let c = without_comment(lines[j]).trim();
                if c.is_empty() || c.starts_with('#') {
                    j += 1;
                    continue;
                }
                break;
            }
            if j >= lines.len() {
                break;
            }
            let header = without_comment(lines[j]).trim();
            if !header.starts_with("pub struct ") {
                i = j + 1;
                continue;
            }
            // Locate the opening `{` of the struct body (skip tuple/unit structs).
            let mut open_line = j;
            while open_line < lines.len() {
                let c = without_comment(lines[open_line]);
                if c.contains('{') || c.contains(';') {
                    break;
                }
                open_line += 1;
            }
            if open_line >= lines.len() || !without_comment(lines[open_line]).contains('{') {
                i = open_line + 1;
                continue;
            }
            let mut depth = 0i32;
            let mut k = open_line;
            while k < lines.len() {
                let c = without_comment(lines[k]);
                let open_cnt = c.bytes().filter(|&b| b == b'{').count() as i32;
                let close_cnt = c.bytes().filter(|&b| b == b'}').count() as i32;
                if k > open_line && depth == 1 {
                    let trimmed = c.trim();
                    if !trimmed.is_empty()
                        && !trimmed.starts_with('#')
                        && !trimmed.starts_with('}')
                        && trimmed.contains(':')
                        && !trimmed.starts_with("pub ")
                    {
                        found.push(Violation::new(&path, k + 1, REASON));
                    }
                }
                depth += open_cnt - close_cnt;
                if depth <= 0 {
                    break;
                }
                k += 1;
            }
            i = k + 1;
        }
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn no_direct_dioxus_core_references_or_deps() {
    assert_eq!(
        shown(&direct_dioxus_core_references(&src_root())),
        BTreeSet::new(),
        "source files must use `dioxus::core::*` rather than `dioxus_core` directly"
    );

    // Also guard integration tests (excluding source_hygiene.rs itself) and workspace Cargo.tomls.
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut violations = BTreeSet::new();
    if let Ok(entries) = std::fs::read_dir(repo_root.join("tests")) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("rs")
                || p.file_name().and_then(|n| n.to_str()) == Some("source_hygiene.rs")
            {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            for (idx, line) in text.lines().enumerate() {
                let code = strip_string_literals(without_comment(line));
                if contains_ident(&code, "dioxus_core") {
                    violations.insert(format!(
                        "tests/{}:{}",
                        p.file_name().unwrap().to_string_lossy(),
                        idx + 1
                    ));
                }
            }
        }
    }
    let mut tomls = vec![repo_root.join("Cargo.toml")];
    if let Ok(entries) = std::fs::read_dir(repo_root.join("crates")) {
        for entry in entries.flatten() {
            let manifest = entry.path().join("Cargo.toml");
            if manifest.is_file() {
                tomls.push(manifest);
            }
        }
    }
    for manifest in tomls {
        let text = std::fs::read_to_string(&manifest).unwrap_or_default();
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.split('#').next().unwrap_or("").trim();
            if trimmed.starts_with("dioxus-core")
                && trimmed["dioxus-core".len()..]
                    .trim_start()
                    .starts_with(['=', '.'])
            {
                let rel = manifest
                    .strip_prefix(repo_root)
                    .unwrap_or(&manifest)
                    .to_string_lossy()
                    .replace('\\', "/");
                violations.insert(format!("{rel}:{}", idx + 1));
            }
        }
    }
    assert_eq!(
        violations,
        BTreeSet::new(),
        "no integration test or Cargo.toml should reference `dioxus_core` / `dioxus-core` directly"
    );
}

#[test]
fn no_removed_dioxus_08_apis() {
    assert_eq!(
        shown(&removed_dioxus_08_apis(&src_root())),
        BTreeSet::new(),
        "avoid Dioxus 0.8-removed/colliding APIs (`ImageData`, `load_error()`, `onmount:`, `DIOXUS_*`, `Portal` item)"
    );
}

#[test]
fn no_private_fields_in_pub_store_derives() {
    assert_eq!(
        shown(&private_fields_in_pub_store_derives(&src_root())),
        BTreeSet::new(),
        "all fields in `pub` `#[derive(Store)]` structs must be `pub` for Dioxus 0.8 witness-type compatibility"
    );
}

// ─── rule 23: no `.limit(0)` on relay subscription filters (P1-20) ──────
//
// `nostr-sdk 0.45.8` with `.verify_subscriptions(true)` treats `.limit(0)` on
// single-filter subscriptions as a zero-event quota, dropping catch-up replay
// and pre-EOSE events. Rely on `.since(...)` (plus an optional non-zero cap).

fn limit_zero_filters(root: &Path) -> Vec<Violation> {
    const REASON: &str = "avoid `.limit(0)` on Nostr filters (drops pre-EOSE/catch-up events under `verify_subscriptions(true)`); rely on `.since(...)` and an optional non-zero cap";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        let raw_lines: Vec<&str> = text.lines().collect();
        let in_test = test_module_lines(&raw_lines);
        for (i, line) in raw_lines.iter().enumerate() {
            if in_test[i] {
                continue;
            }
            let code = strip_string_literals(without_comment(line));
            if code.contains(".limit(0)") {
                // Local nostrdb (`ndb_filter`) subscriptions intentionally pass
                // `.limit(0)` to mean "future local events only" (not sent to relays).
                let ctx_start = i.saturating_sub(6);
                let is_local_ndb = raw_lines[ctx_start..=i].iter().any(|l| {
                    let c = without_comment(l);
                    c.contains("ndb_filter") || c.contains("sdk_filters_to_ndb_jsons")
                });
                if !is_local_ndb {
                    found.push(Violation::new(path, i + 1, REASON));
                }
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn no_limit_zero_relay_subscription_filters() {
    assert_eq!(
        shown(&limit_zero_filters(&src_root())),
        BTreeSet::new(),
        "single-filter `.limit(0)` subscriptions drop pre-EOSE events under nostr-sdk 0.45 verify_subscriptions(true)"
    );
}

// ─── rule 24: no `EventHandler::new` / `Callback::new` in render bodies (P1-18) ──
//
// Calling `EventHandler::new(...)` or `Callback::new(...)` directly inside a
// component render body or `for` loop allocates a generational closure slot in
// the component's `Owner` on EVERY re-render and leaks it until unmount. Pass
// bare closures directly to `EventHandler<T>` / `Option<EventHandler<T>>` props
// or memoize with `use_callback(...)`.

fn render_body_callback_new_leaks(root: &Path) -> Vec<Violation> {
    const REASON: &str = "calling `EventHandler::new` / `Callback::new` in render bodies leaks scope-lifetime closures on every re-render: pass a bare closure directly to props or use `use_callback(...)`";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        let raw_lines: Vec<&str> = text.lines().collect();
        let in_test = test_module_lines(&raw_lines);
        for (i, line) in raw_lines.iter().enumerate() {
            if in_test[i] {
                continue;
            }
            let code = strip_string_literals(without_comment(line));
            if code.contains("EventHandler::new(") || code.contains("Callback::new(") {
                found.push(Violation::new(path, i + 1, REASON));
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn no_render_body_event_handler_or_callback_new() {
    assert_eq!(
        shown(&render_body_callback_new_leaks(&src_root())),
        BTreeSet::new(),
        "replace `EventHandler::new` / `Callback::new` in render bodies with bare closures or `use_callback(...)`"
    );
}

// ─── rule 25: no ignored Dioxus `key:` outside iterator loops (P1-02) ───
//
// In Dioxus 0.7/0.8, `key:` attributes are ONLY honored on nodes rendered as
// direct children of a `for ... in ... { ... }` loop (or an iterator `.map(...)`
// returning `rsx! { ... }`). `key:` on a direct `rsx!` root, nested element, or
// `if`/`match` arm is silently ignored (and triggers unused-variable warnings
// in `--release`). Wrap keyed remounts in `for _ in std::iter::once(()) { ... }`
// or convert props to `ReadSignal<T>`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RsxFrame {
    RsxRoot { in_iter_context: bool },
    ForBody,
    ControlFlow { in_iter_context: bool },
    Node { parent_is_iter: bool },
    RustBlock { in_iter_context: bool },
}

fn rsx_brace_header(masked: &str, open_brace: usize) -> &str {
    let bytes = masked.as_bytes();
    let mut i = open_brace;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b')' => paren += 1,
            b'(' => paren = (paren - 1).max(0),
            b']' => bracket += 1,
            b'[' => bracket = (bracket - 1).max(0),
            b'{' | b'}' | b';' if paren == 0 && bracket == 0 => {
                return masked[i + 1..open_brace].trim();
            }
            b',' if paren == 0 && bracket == 0 => {
                return masked[i + 1..open_brace].trim();
            }
            _ => {}
        }
    }
    masked[..open_brace].trim()
}

/// Returns true if the enclosing Rust function containing `pos` is annotated
/// with `#[component]` (so a root `key:` on its returned `rsx!` is ignored by
/// Dioxus, whereas a non-component helper `fn render_row(...) -> Element` may
/// legitimately return a keyed root `VNode` to a caller's `for` loop).
fn inside_dioxus_component_fn(raw_lines: &[&str], pos_line_1based: usize) -> bool {
    let mut idx = pos_line_1based.saturating_sub(1);
    while idx > 0 {
        let trimmed = without_comment(raw_lines[idx]).trim();
        if trimmed.starts_with("pub fn ")
            || trimmed.starts_with("pub(crate) fn ")
            || trimmed.starts_with("pub(super) fn ")
            || trimmed.starts_with("fn ")
        {
            // Look up to 8 lines above `fn` for `#[component]` (skipping docs/attrs).
            let start = idx.saturating_sub(8);
            for line in &raw_lines[start..idx] {
                let t = without_comment(line).trim();
                if t == "#[component]" || t.starts_with("#[component(") {
                    return true;
                }
            }
            return false;
        }
        idx -= 1;
    }
    false
}

fn non_loop_rsx_key_attributes(root: &Path) -> Vec<Violation> {
    const REASON: &str = "Dioxus ignores `key:` on nested children or non-iterator `if`/`match`/component roots: wrap in `for _ in std::iter::once(()) { ... }`, move `key:` to the loop's direct child, or use `ReadSignal<T>` props";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        let masked = mask_strings_and_comments(text);
        let raw_lines: Vec<&str> = text.lines().collect();
        let in_test = test_module_lines(&raw_lines);
        let bytes = masked.as_bytes();

        // Find every top-level `rsx!` macro invocation and inspect its brace-delimited body.
        let mut search_from = 0usize;
        while let Some(rel) = masked[search_from..].find("rsx!") {
            let rsx_pos = search_from + rel;
            search_from = rsx_pos + 4;
            if rsx_pos > 0 && is_ident_char(bytes[rsx_pos - 1]) {
                continue;
            }
            let rsx_line = line_of(&masked, rsx_pos);
            if rsx_line >= 1 && rsx_line <= in_test.len() && in_test[rsx_line - 1] {
                continue;
            }
            // Locate opening `{` after `rsx!`
            let mut open = rsx_pos + 4;
            while open < bytes.len() && bytes[open].is_ascii_whitespace() {
                open += 1;
            }
            if open >= bytes.len() || bytes[open] != b'{' {
                continue;
            }
            // Check whether this `rsx!` is returned directly from an iterator
            // `.map(`/`.filter_map(`/`.flat_map(` closure or a non-component
            // helper function (which callers may invoke inside a `for` loop).
            let prefix_start = rsx_pos.saturating_sub(240);
            let before = &masked[prefix_start..rsx_pos];
            let is_iter_closure = before.contains(".map(")
                || before.contains(".filter_map(")
                || before.contains(".flat_map(");
            let is_component = inside_dioxus_component_fn(&raw_lines, rsx_line);
            let root_in_iter = is_iter_closure || !is_component;

            let mut stack: Vec<RsxFrame> = vec![RsxFrame::RsxRoot {
                in_iter_context: root_in_iter,
            }];
            let mut i = open + 1;
            // Track whether we are inside an attribute/prop expression (after `name:` in an RsxFrame::Node).
            let mut in_prop_expr_at_depth: Option<usize> = None;
            let mut paren_depth: i32 = 0;

            while i < bytes.len() && !stack.is_empty() {
                let top = *stack.last().unwrap();
                let b = bytes[i];
                if b == b'(' {
                    paren_depth += 1;
                    i += 1;
                    continue;
                }
                if b == b')' {
                    paren_depth = (paren_depth - 1).max(0);
                    i += 1;
                    continue;
                }
                if b == b',' && paren_depth == 0 && in_prop_expr_at_depth == Some(stack.len()) {
                    in_prop_expr_at_depth = None;
                    i += 1;
                    continue;
                }
                if b == b'}' {
                    if in_prop_expr_at_depth == Some(stack.len()) {
                        in_prop_expr_at_depth = None;
                    }
                    stack.pop();
                    i += 1;
                    continue;
                }
                if b == b'{' {
                    let top_iter_ctx = match top {
                        RsxFrame::ForBody => true,
                        RsxFrame::RsxRoot { in_iter_context }
                        | RsxFrame::ControlFlow { in_iter_context }
                        | RsxFrame::RustBlock { in_iter_context } => in_iter_context,
                        RsxFrame::Node { .. } => false,
                    };
                    let back = masked[..i].trim_end();
                    let frame = if back.ends_with("rsx!") {
                        let nest_start = back.len().saturating_sub(240);
                        let nest_before = &back[nest_start..back.len() - 4];
                        let is_iter_map = nest_before.contains(".map(")
                            || nest_before.contains(".filter_map(")
                            || nest_before.contains(".flat_map(");
                        let inherited = in_prop_expr_at_depth.is_none() && top_iter_ctx;
                        RsxFrame::RsxRoot {
                            in_iter_context: inherited || is_iter_map,
                        }
                    } else if matches!(top, RsxFrame::RustBlock { .. })
                        || in_prop_expr_at_depth.is_some()
                    {
                        RsxFrame::RustBlock {
                            in_iter_context: in_prop_expr_at_depth.is_none() && top_iter_ctx,
                        }
                    } else {
                        let header = rsx_brace_header(&masked, i);
                        if header.is_empty() {
                            RsxFrame::RustBlock {
                                in_iter_context: top_iter_ctx,
                            }
                        } else if header.starts_with("for ") || header.starts_with("for(") {
                            RsxFrame::ForBody
                        } else if header.starts_with("if ")
                            || header.starts_with("else")
                            || header.starts_with("match ")
                            || header.contains("=>")
                        {
                            RsxFrame::ControlFlow {
                                in_iter_context: top_iter_ctx,
                            }
                        } else {
                            RsxFrame::Node {
                                parent_is_iter: top_iter_ctx,
                            }
                        }
                    };
                    stack.push(frame);
                    i += 1;
                    continue;
                }

                // Inside an RSX Node at top-level (not inside a prop value expression),
                // detect `key:` vs other `prop:` attributes.
                if let RsxFrame::Node { parent_is_iter } = top
                    && in_prop_expr_at_depth.is_none()
                    && paren_depth == 0
                    && is_ident_char(b)
                {
                    let start = i;
                    while i < bytes.len() && is_ident_char(bytes[i]) {
                        i += 1;
                    }
                    let word = &masked[start..i];
                    let mut j = i;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len()
                        && bytes[j] == b':'
                        && bytes.get(j + 1) != Some(&b':')
                    {
                        if word == "key" && !parent_is_iter {
                            let lno = line_of(&masked, start);
                            if !(lno >= 1 && lno <= in_test.len() && in_test[lno - 1]) {
                                found.push(Violation::new(path, lno, REASON));
                            }
                        }
                        in_prop_expr_at_depth = Some(stack.len());
                        i = j + 1;
                        continue;
                    }
                    continue;
                }

                i += 1;
            }
            search_from = i.max(search_from);
        }
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn no_non_loop_rsx_key_attributes() {
    assert_eq!(
        shown(&non_loop_rsx_key_attributes(&src_root())),
        BTreeSet::new(),
        "Dioxus ignores `key:` on nodes that are not direct iterator children (`for ... in ...` or `.map(...)`)"
    );
}

// ─── rule 26: Dioxus Rules of Hooks in `#[component]` functions (P0-06) ─
//
// Dioxus stores hooks in a per-scope `Vec<Box<dyn Any>>` indexed sequentially
// on each render. Calling any hook (`use_*(` / `try_use_*(`) after an early
// `return` or inside a conditional/loop branch (`if`/`else`/`match`/`for`/
// `while`/`loop`, including inside `rsx!`) shifts hook indices, leaks hooks on
// branch toggles, and panics when slot types diverge. Non-hook context/router
// lookups (`consume_context`, `try_consume_context`, `consume_toast`,
// `navigator`, `router`, `try_router`) and `use_reactive` do NOT allocate hook
// slots and are explicitly allowed anywhere.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HookFrameKind {
    Root,
    Plain,
    CfgBlock,
    Cond,
    Rsx,
    Skip,
}

#[derive(Clone, Copy, Debug)]
struct HookFrame {
    kind: HookFrameKind,
    saw_return: bool,
    saw_cond_return: bool,
}

fn starts_with_kw(s: &str, kw: &str) -> bool {
    s.strip_prefix(kw)
        .is_some_and(|after| after.is_empty() || !is_ident_char(after.as_bytes()[0]))
}

fn ends_with_kw(s: &str, kw: &str) -> bool {
    s.strip_suffix(kw).is_some_and(|before| {
        before
            .as_bytes()
            .last()
            .is_none_or(|&b| !is_ident_char(b))
    })
}

fn strip_leading_attrs_and_ws(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if !s.starts_with("#[") {
            return s;
        }
        let bytes = s.as_bytes();
        let mut depth = 0i32;
        let mut i = 1usize;
        while i < bytes.len() {
            match bytes[i] {
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    if depth <= 0 {
                        i += 1;
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        s = &s[i..];
    }
}

fn hook_header_is_cfg_only(hdr: &str) -> bool {
    let t = hdr.trim();
    t.starts_with("#[") && t.contains("#[cfg(") && strip_leading_attrs_and_ws(t).is_empty()
}

fn hook_header_ends_with_closure_params(hdr: &str) -> bool {
    let mut s = hdr.trim_end();
    if let Some(arrow) = s.rfind("->") {
        let before = s[..arrow].trim_end();
        let after = &s[arrow + 2..];
        if before.ends_with('|') && !after.contains(';') && !after.contains("=>") {
            s = before;
        }
    }
    if !s.ends_with('|') {
        return false;
    }
    if s.ends_with("||") {
        return true;
    }
    let bytes = s.as_bytes();
    let mut i = bytes.len() - 1;
    while i > 0 {
        i -= 1;
        if bytes[i] == b'|' {
            return i == 0 || bytes[i - 1] != b'|';
        }
        if matches!(bytes[i], b';' | b'{' | b'}') {
            return false;
        }
    }
    false
}

fn hook_header_starts_item_def(hdr: &str) -> bool {
    let mut s = strip_leading_attrs_and_ws(hdr);
    if starts_with_kw(s, "pub") {
        s = s[3..].trim_start();
        if let Some(after_paren) = s.strip_prefix('(')
            && let Some(close) = after_paren.find(')')
        {
            s = after_paren[close + 1..].trim_start();
        }
    }
    for kw in ["async", "unsafe", "const"] {
        if starts_with_kw(s, kw) {
            s = s[kw.len()..].trim_start();
        }
    }
    ["fn", "struct", "enum", "impl", "trait", "mod"]
        .iter()
        .any(|kw| starts_with_kw(s, kw))
}

fn hook_header_is_async_block(hdr: &str) -> bool {
    let s = hdr.trim_end();
    if ends_with_kw(s, "async") {
        return true;
    }
    if let Some(before) = s.strip_suffix("move")
        && before
            .as_bytes()
            .last()
            .is_none_or(|&b| !is_ident_char(b))
    {
        return ends_with_kw(before.trim_end(), "async");
    }
    false
}

fn is_cond_clause(s: &str) -> bool {
    let s = strip_leading_attrs_and_ws(s).trim();
    if s.is_empty() {
        return false;
    }
    if ["if", "else", "match", "for", "while", "loop"]
        .iter()
        .any(|kw| starts_with_kw(s, kw))
    {
        return true;
    }
    if ends_with_kw(s, "else") || s.ends_with("=>") {
        return true;
    }
    if starts_with_kw(s, "let")
        && let Some((_, rhs)) = s.split_once('=')
    {
        let rhs = rhs.trim_start();
        if ["if", "match", "loop"]
            .iter()
            .any(|kw| starts_with_kw(rhs, kw))
        {
            return true;
        }
    }
    false
}

fn last_top_level_comma_tail(hdr: &str) -> &str {
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut last_comma = None;
    for (idx, &b) in hdr.as_bytes().iter().enumerate() {
        match b {
            b'(' => paren += 1,
            b')' => paren = (paren - 1).max(0),
            b'[' => bracket += 1,
            b']' => bracket = (bracket - 1).max(0),
            b',' if paren == 0 && bracket == 0 => last_comma = Some(idx),
            _ => {}
        }
    }
    match last_comma {
        Some(idx) => hdr[idx + 1..].trim(),
        None => hdr,
    }
}

fn hook_header_is_cond(hdr: &str) -> bool {
    is_cond_clause(hdr) || is_cond_clause(last_top_level_comma_tail(hdr))
}

fn precedes_closure_start(prefix: &str) -> bool {
    let trimmed = prefix.trim_end();
    matches!(
        trimmed.as_bytes().last().copied(),
        None | Some(b'(' | b',' | b':' | b'=' | b'{' | b'>')
    ) || ends_with_kw(trimmed, "move")
}

fn skip_expr_closure(body: &str, after_pipes: usize) -> Option<usize> {
    let bytes = body.as_bytes();
    let mut p = after_pipes;
    while p < bytes.len() && bytes[p].is_ascii_whitespace() {
        p += 1;
    }
    if p >= bytes.len() || bytes[p] == b'{' || body[p..].starts_with("->") {
        return None;
    }
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut brace = 0i32;
    while p < bytes.len() {
        match bytes[p] {
            b'(' => paren += 1,
            b')' => {
                if paren == 0 {
                    break;
                }
                paren -= 1;
            }
            b'[' => bracket += 1,
            b']' => {
                if bracket == 0 {
                    break;
                }
                bracket -= 1;
            }
            b'{' => brace += 1,
            b'}' => {
                if brace == 0 {
                    break;
                }
                brace -= 1;
            }
            b',' | b';' if paren == 0 && bracket == 0 && brace == 0 => break,
            _ => {}
        }
        p += 1;
    }
    Some(p)
}

fn is_dioxus_hook_ident(word: &str) -> bool {
    if matches!(
        word,
        "use_reactive"
            | "consume_context"
            | "try_consume_context"
            | "consume_toast"
            | "navigator"
            | "router"
            | "try_router"
    ) {
        return false;
    }
    word.starts_with("use_") || word.starts_with("try_use_")
}

fn conditional_or_post_return_hooks(root: &Path) -> Vec<Violation> {
    const REASON_RETURN: &str = "Dioxus hook called after an early `return` inside `#[component]`: hoist all hooks unconditionally above every early return or extract a child `#[component]`";
    const REASON_COND: &str = "Dioxus hook called inside a conditional or loop branch (`if`/`else`/`match`/`for`/`while`/`loop`) in `#[component]`: hoist hooks unconditionally to top-level component scope or extract a child `#[component]`";
    let mut found = Vec::new();
    for (path, text) in &source(root) {
        if !text.contains("#[component") {
            continue;
        }
        let raw_lines: Vec<&str> = text.lines().collect();
        let in_test = test_module_lines(&raw_lines);
        let masked = mask_strings_and_comments(text);
        let mbytes = masked.as_bytes();
        let mut cur = 0usize;

        while let Some(rel) = masked[cur..].find("#[component") {
            let attr_at = cur + rel;
            let after_tag = attr_at + "#[component".len();
            cur = after_tag;
            if !matches!(mbytes.get(after_tag), Some(b']' | b'(')) {
                continue;
            }
            let attr_line = line_of(&masked, attr_at);
            if attr_line >= 1 && attr_line <= in_test.len() && in_test[attr_line - 1] {
                continue;
            }
            // Advance past `#[component...]`
            let mut scan = attr_at + 2;
            let mut bdepth = 1i32;
            while scan < mbytes.len() && bdepth > 0 {
                match mbytes[scan] {
                    b'[' => bdepth += 1,
                    b']' => bdepth -= 1,
                    _ => {}
                }
                scan += 1;
            }
            let rest = strip_leading_attrs_and_ws(&masked[scan..]);
            let fn_start = masked.len() - rest.len();
            let mut sig = rest;
            if starts_with_kw(sig, "pub") {
                sig = sig[3..].trim_start();
                if let Some(after_paren) = sig.strip_prefix('(')
                    && let Some(close) = after_paren.find(')')
                {
                    sig = after_paren[close + 1..].trim_start();
                }
            }
            if !starts_with_kw(sig, "fn") {
                continue;
            }
            let Some(open_paren_rel) = masked[fn_start..].find('(') else {
                continue;
            };
            let paren_pos = fn_start + open_paren_rel;
            let params_len = delimited(&masked, paren_pos).len();
            let after_params = (paren_pos + 1 + params_len + 1).min(masked.len());
            let Some(open_brace_rel) = masked[after_params..].find('{') else {
                continue;
            };
            let body_open = after_params + open_brace_rel;
            let body = delimited(&masked, body_open);
            let body_offset = body_open + 1;
            let bytes = body.as_bytes();

            let mut stack = vec![HookFrame {
                kind: HookFrameKind::Root,
                saw_return: false,
                saw_cond_return: false,
            }];
            let mut i = 0usize;
            while i < bytes.len() {
                let b = bytes[i];
                if b.is_ascii_whitespace() {
                    i += 1;
                    continue;
                }
                if b == b'}' {
                    if stack.len() > 1
                        && let Some(popped) = stack.pop()
                        && let Some(parent) = stack.last_mut()
                    {
                        match popped.kind {
                            HookFrameKind::Cond => {
                                if popped.saw_return {
                                    parent.saw_return = true;
                                    parent.saw_cond_return = true;
                                }
                            }
                            HookFrameKind::Plain | HookFrameKind::Rsx => {
                                if popped.saw_return {
                                    parent.saw_return = true;
                                }
                                if popped.saw_cond_return {
                                    parent.saw_cond_return = true;
                                }
                            }
                            HookFrameKind::CfgBlock => {
                                if popped.saw_cond_return {
                                    parent.saw_return = true;
                                    parent.saw_cond_return = true;
                                }
                            }
                            HookFrameKind::Root | HookFrameKind::Skip => {}
                        }
                    }
                    i += 1;
                    continue;
                }
                if b == b'{' {
                    let kind = if stack.iter().any(|f| f.kind == HookFrameKind::Skip) {
                        HookFrameKind::Skip
                    } else if body[..i].trim_end().ends_with("rsx!") {
                        HookFrameKind::Rsx
                    } else {
                        let mut hdr_start = i;
                        let mut pd = 0i32;
                        let mut bd = 0i32;
                        while hdr_start > 0 {
                            hdr_start -= 1;
                            match bytes[hdr_start] {
                                b')' => pd += 1,
                                b'(' => pd = (pd - 1).max(0),
                                b']' => bd += 1,
                                b'[' => bd = (bd - 1).max(0),
                                b';' | b'{' | b'}' if pd == 0 && bd == 0 => {
                                    hdr_start += 1;
                                    break;
                                }
                                _ => {}
                            }
                        }
                        let hdr = body[hdr_start..i].trim();
                        if hook_header_is_async_block(hdr)
                            || hook_header_ends_with_closure_params(hdr)
                            || hook_header_starts_item_def(hdr)
                        {
                            HookFrameKind::Skip
                        } else if hook_header_is_cfg_only(hdr) {
                            HookFrameKind::CfgBlock
                        } else if hook_header_is_cond(hdr) {
                            HookFrameKind::Cond
                        } else {
                            HookFrameKind::Plain
                        }
                    };
                    stack.push(HookFrame {
                        kind,
                        saw_return: false,
                        saw_cond_return: false,
                    });
                    i += 1;
                    continue;
                }
                if stack.iter().any(|f| f.kind == HookFrameKind::Skip) {
                    i += body[i..].chars().next().map_or(1, char::len_utf8);
                    continue;
                }
                // Skip expression closures without `{` (`|x| expr` / `|| expr`).
                if b == b'|' {
                    if bytes.get(i + 1) == Some(&b'|') {
                        if precedes_closure_start(&body[..i])
                            && let Some(next_i) = skip_expr_closure(body, i + 2)
                        {
                            i = next_i;
                            continue;
                        }
                        i += 2;
                        continue;
                    }
                    if (i == 0 || bytes[i - 1] != b'|')
                        && precedes_closure_start(&body[..i])
                        && let Some(rel_end) = body[i + 1..].find('|')
                    {
                        let param_slice = &body[i + 1..i + 1 + rel_end];
                        if !param_slice.contains('\n')
                            && !param_slice.contains(';')
                            && let Some(next_i) = skip_expr_closure(body, i + 1 + rel_end + 1)
                        {
                            i = next_i;
                            continue;
                        }
                    }
                    i += 1;
                    continue;
                }
                if b.is_ascii_alphabetic() || b == b'_' {
                    let start = i;
                    i += 1;
                    while i < bytes.len() && is_ident_char(bytes[i]) {
                        i += 1;
                    }
                    let word = &body[start..i];
                    if word == "return" {
                        if let Some(top) = stack.last_mut() {
                            top.saw_return = true;
                        }
                    } else if is_dioxus_hook_ident(word) {
                        let is_method = body[..start].trim_end().ends_with('.');
                        let after = body[i..].trim_start();
                        let is_call = after.starts_with('(') || after.starts_with("::<");
                        if !is_method && is_call {
                            let in_cond = stack.iter().any(|f| f.kind == HookFrameKind::Cond);
                            let after_ret = stack.iter().any(|f| f.saw_return);
                            if in_cond || after_ret {
                                let lno = line_of(&masked, body_offset + start);
                                if !(lno >= 1 && lno <= in_test.len() && in_test[lno - 1]) {
                                    found.push(Violation::new(
                                        path,
                                        lno,
                                        if in_cond { REASON_COND } else { REASON_RETURN },
                                    ));
                                }
                            }
                        }
                    }
                    continue;
                }
                i += body[i..].chars().next().map_or(1, char::len_utf8);
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn no_conditional_or_post_return_hooks() {
    assert_eq!(
        shown(&conditional_or_post_return_hooks(&src_root())),
        BTreeSet::new(),
        "Dioxus hooks in `#[component]` functions must be called unconditionally before any early `return` and outside `if`/`match`/loop branches"
    );
}

#[test]
fn flags_conditional_and_post_return_hooks() {
    let dir = std::env::temp_dir().join(format!(
        "nostrblue_hygiene_hook_order_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sample = dir.join("hooks_sample.rs");
    std::fs::write(
        &sample,
        r#"#[component]
fn BadAfterReturn(show: bool) -> Element {
    if !show {
        return rsx! {};
    }
    let _s = use_signal(|| 0);
    let _ctx = try_use_context::<usize>();
    rsx! {}
}

#[component]
fn BadInRsxCond(show: bool) -> Element {
    rsx! {
        div {
            class: "p-2",
            if show {
                {
                    let _s = use_signal(|| None::<u8>);
                    rsx! {}
                }
            }
        }
    }
}

#[component]
fn GoodNonHookLookupsAfterReturn(open: bool) -> Element {
    if !open {
        return rsx! {};
    }
    let _toast = consume_toast();
    let _nav = navigator();
    let _r = router();
    let _tr = try_router();
    let _c = consume_context::<usize>();
    let _tc = try_consume_context::<usize>();
    let _m = foo.use_custom_method();
    rsx! {}
}

#[component]
fn GoodClosureReturnBeforeHook(ready: bool) -> Element {
    use_effect(move || {
        if !ready {
            return;
        }
    });
    let _cb = use_callback(move |_: ()| {
        if !ready {
            return;
        }
    });
    let _s = use_signal(|| 0);
    rsx! {}
}

#[component]
fn GoodMutuallyExclusiveCfg() -> Element {
    #[cfg(not(feature = "native"))]
    {
        return rsx! {};
    }
    #[cfg(feature = "native")]
    {
        let _s = use_signal(|| 0);
        rsx! {}
    }
}

fn plain_helper_not_a_component(flag: bool) {
    if !flag {
        return;
    }
    let _ = use_non_hook_helper();
}
"#,
    )
    .unwrap();
    let found = conditional_or_post_return_hooks(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    let lines: Vec<usize> = found.iter().map(|v| v.line).collect();
    assert_eq!(
        lines,
        vec![6, 7, 18],
        "expected hook-order violations strictly on lines 6, 7, and 18, got {found:?}"
    );
}

// ─── rule: i18n zero unreferenced keys & 100% locale parity ─────────────
//
// Every canonical English key in `crates/core/src/stores/ui/i18n.rs`
// (`build_english_strings`) must be referenced in production source code
// (either directly or via its plural stem for `tr_plural`), and every
// locale catalog under `assets/locales/*.json` must be valid JSON with an
// identical key set, non-empty string values, and identical `{placeholder}`
// sets compared to English.

fn parse_rust_i18n_string_literal(s: &str, start: usize) -> Option<(String, usize)> {
    let rest = s.get(start..)?;
    if !rest.starts_with('"') {
        return None;
    }
    let mut out = String::new();
    let mut chars = rest[1..].char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '"' => return Some((out, start + 1 + idx + 1)),
            '\\' => {
                let (_, esc) = chars.next()?;
                match esc {
                    '\n' => {
                        while let Some(&(_, ws)) = chars.peek() {
                            if matches!(ws, ' ' | '\t' | '\r' | '\n') {
                                chars.next();
                            } else {
                                break;
                            }
                        }
                    }
                    '\r' => {
                        if let Some(&(_, '\n')) = chars.peek() {
                            chars.next();
                        }
                        while let Some(&(_, ws)) = chars.peek() {
                            if matches!(ws, ' ' | '\t' | '\r' | '\n') {
                                chars.next();
                            } else {
                                break;
                            }
                        }
                    }
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    '\'' => out.push('\''),
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    None
}

fn parse_english_i18n_catalog(i18n_src: &str) -> std::collections::BTreeMap<String, String> {
    let start = i18n_src
        .find("fn build_english_strings()")
        .expect("build_english_strings() not found in crates/core/src/stores/ui/i18n.rs");
    let end = i18n_src[start..]
        .find("fn english_strings()")
        .map(|rel| start + rel)
        .expect("english_strings() not found after build_english_strings()");
    let body = &i18n_src[start..end];

    let mut catalog = std::collections::BTreeMap::new();
    let mut cursor = 0usize;
    while let Some(rel) = body[cursor..].find("m.insert(") {
        let m_pos = cursor + rel;
        if !is_code(body, m_pos) {
            cursor = m_pos + "m.insert(".len();
            continue;
        }
        let mut p = m_pos + "m.insert(".len();
        while body.as_bytes().get(p).is_some_and(u8::is_ascii_whitespace) {
            p += 1;
        }
        let (key, after_key) = parse_rust_i18n_string_literal(body, p)
            .unwrap_or_else(|| panic!("failed to parse i18n key literal at byte {p}"));
        p = after_key;
        while body
            .as_bytes()
            .get(p)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b',')
        {
            p += 1;
        }
        let (val, after_val) = parse_rust_i18n_string_literal(body, p)
            .unwrap_or_else(|| panic!("failed to parse i18n value literal for key `{key}`"));
        assert!(
            !val.trim().is_empty(),
            "empty English canonical translation for key `{key}`"
        );
        assert!(
            catalog.insert(key.clone(), val).is_none(),
            "duplicate canonical English i18n key `{key}` in build_english_strings()"
        );
        cursor = after_val;
    }
    assert!(
        !catalog.is_empty(),
        "parsed 0 keys from build_english_strings() in i18n.rs"
    );
    catalog
}

fn extract_i18n_placeholders(s: &str) -> BTreeSet<String> {
    let mut placeholders = BTreeSet::new();
    let mut rest = s;
    while let Some(start) = rest.find('{') {
        rest = &rest[start + 1..];
        if let Some(end) = rest.find('}') {
            let name = &rest[..end];
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                placeholders.insert(name.to_string());
            }
            rest = &rest[end + 1..];
        } else {
            break;
        }
    }
    placeholders
}

fn collect_i18n_key_tokens(line: &str, out: &mut std::collections::HashSet<String>) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let start = i + 1;
            let mut j = start;
            let mut has_dot = false;
            while j < bytes.len() {
                let b = bytes[j];
                if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
                    j += 1;
                } else if b == b'.' {
                    has_dot = true;
                    j += 1;
                } else {
                    break;
                }
            }
            let closed_by_quote = j < bytes.len() && bytes[j] == b'"';
            let closed_by_escaped_quote =
                j + 1 < bytes.len() && bytes[j] == b'\\' && bytes[j + 1] == b'"';
            if has_dot && j > start && (closed_by_quote || closed_by_escaped_quote) {
                out.insert(line[start..j].to_string());
                i = j;
                continue;
            }
        }
        i += 1;
    }
}

#[test]
fn no_unreferenced_i18n_keys_and_full_locale_parity() {
    const PLURAL_SUFFIXES: &[&str] = &[
        "_zero",
        "_one",
        "_two",
        "_few",
        "_many",
        "_other",
        "_99_plus",
    ];

    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let i18n_rel = "crates/core/src/stores/ui/i18n.rs";
    let i18n_src = std::fs::read_to_string(manifest.join(i18n_rel))
        .expect("read crates/core/src/stores/ui/i18n.rs");
    let english_catalog = parse_english_i18n_catalog(&i18n_src);

    // 1. Verify every canonical English key is referenced in non-test production source.
    let mut referenced_tokens = std::collections::HashSet::new();
    for (path, text) in &source(&src_root()) {
        if path == i18n_rel {
            continue;
        }
        let raw_lines: Vec<&str> = text.lines().collect();
        let in_test = test_module_lines(&raw_lines);
        for (idx, line) in raw_lines.iter().enumerate() {
            if in_test[idx] {
                continue;
            }
            let code = without_comment(line);
            collect_i18n_key_tokens(code, &mut referenced_tokens);
        }
    }

    let unreferenced: Vec<&str> = english_catalog
        .keys()
        .map(String::as_str)
        .filter(|key| {
            let direct = referenced_tokens.contains(*key);
            let via_plural_stem = PLURAL_SUFFIXES.iter().any(|suffix| {
                key.strip_suffix(suffix)
                    .is_some_and(|stem| referenced_tokens.contains(stem))
            });
            !(direct || via_plural_stem)
        })
        .collect();

    assert!(
        unreferenced.is_empty(),
        "Found {} unreferenced i18n key(s) in build_english_strings(): {:?}",
        unreferenced.len(),
        unreferenced
    );

    // 2. Verify every locale JSON catalog under assets/locales/*.json has valid
    //    JSON, 100% key parity, non-empty string values, and 100% placeholder parity.
    let locales_dir = manifest.join("assets/locales");
    let mut locale_files: Vec<PathBuf> = std::fs::read_dir(&locales_dir)
        .expect("read assets/locales directory")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
        .collect();
    locale_files.sort();
    assert!(
        !locale_files.is_empty(),
        "expected locale JSON catalogs under assets/locales/"
    );

    let expected_keys: BTreeSet<&str> = english_catalog.keys().map(String::as_str).collect();
    for locale_path in locale_files {
        let filename = locale_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("<unknown>");
        let raw = std::fs::read_to_string(&locale_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", locale_path.display()));
        let parsed: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("invalid JSON in assets/locales/{filename}: {e}"));
        let obj = parsed
            .as_object()
            .unwrap_or_else(|| panic!("assets/locales/{filename} root must be a JSON object"));

        let actual_keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
        let missing: Vec<&str> = expected_keys.difference(&actual_keys).copied().collect();
        let extra: Vec<&str> = actual_keys.difference(&expected_keys).copied().collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "key parity mismatch in assets/locales/{filename}: missing={missing:?}, extra={extra:?}"
        );

        for (key, en_val) in &english_catalog {
            let val = obj
                .get(key)
                .and_then(serde_json::Value::as_str)
                .unwrap_or_else(|| {
                    panic!("assets/locales/{filename} key `{key}` must be a string value")
                });
            assert!(
                !val.trim().is_empty(),
                "empty translation for key `{key}` in assets/locales/{filename}"
            );
            let expected_ph = extract_i18n_placeholders(en_val);
            let actual_ph = extract_i18n_placeholders(val);
            assert_eq!(
                actual_ph, expected_ph,
                "placeholder mismatch for key `{key}` in assets/locales/{filename}: expected {expected_ph:?}, got {actual_ph:?}"
            );
        }
    }
}

#[test]
fn android_nine_domain_backup_exclusion_hardening() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let android_manifest = std::fs::read_to_string(manifest.join("android/AndroidManifest.xml"))
        .expect("read android/AndroidManifest.xml");
    assert!(
        android_manifest.contains("android:allowBackup=\"false\""),
        "AndroidManifest.xml must declare android:allowBackup=\"false\""
    );
    assert!(
        android_manifest.contains("android:fullBackupContent=\"@xml/backup_rules\""),
        "AndroidManifest.xml must declare android:fullBackupContent=\"@xml/backup_rules\""
    );
    assert!(
        android_manifest.contains("android:dataExtractionRules=\"@xml/data_extraction_rules\""),
        "AndroidManifest.xml must declare android:dataExtractionRules=\"@xml/data_extraction_rules\""
    );

    let data_extraction =
        std::fs::read_to_string(manifest.join("android/res/xml/data_extraction_rules.xml"))
            .expect("read android/res/xml/data_extraction_rules.xml");
    let backup_rules = std::fs::read_to_string(manifest.join("android/res/xml/backup_rules.xml"))
        .expect("read android/res/xml/backup_rules.xml");

    let cloud_section = data_extraction
        .split("<cloud-backup>")
        .nth(1)
        .and_then(|s| s.split("</cloud-backup>").next())
        .expect("data_extraction_rules.xml missing <cloud-backup>");
    let transfer_section = data_extraction
        .split("<device-transfer>")
        .nth(1)
        .and_then(|s| s.split("</device-transfer>").next())
        .expect("data_extraction_rules.xml missing <device-transfer>");

    for domain in [
        "root",
        "file",
        "database",
        "sharedpref",
        "external",
        "device_root",
        "device_file",
        "device_database",
        "device_sharedpref",
    ] {
        let needle = format!("<exclude domain=\"{domain}\" path=\".\" />");
        assert!(
            cloud_section.contains(&needle),
            "data_extraction_rules.xml <cloud-backup> missing {needle}"
        );
        assert!(
            transfer_section.contains(&needle),
            "data_extraction_rules.xml <device-transfer> missing {needle}"
        );
        assert!(
            backup_rules.contains(&needle),
            "backup_rules.xml missing {needle}"
        );
    }
}
