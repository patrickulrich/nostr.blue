//! Pure-Rust, zero-dependency lexical syntax highlighter for `/code` surfaces.
//!
//! Designed for minimal WASM footprint and deterministic O(n) single-pass
//! tokenization across 18+ programming and markup languages. Tokens map onto
//! semantic `.nb-tok-*` CSS classes harmonized for Light and Dark themes in
//! `tailwind.css`.

/// Semantic token category mapped to `.nb-tok-*` classes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    Plain,
    Keyword,
    Type,
    String,
    Number,
    Comment,
    Function,
    Operator,
    Macro,
    Attribute,
    Tag,
    Property,
    Constant,
    DiffAdd,
    DiffDel,
    DiffHunk,
}

impl TokenKind {
    /// CSS class for rendering this token inside code and diff viewers.
    pub const fn css_class(self) -> &'static str {
        match self {
            Self::Plain => "",
            Self::Keyword => "nb-tok-keyword",
            Self::Type => "nb-tok-type",
            Self::String => "nb-tok-string",
            Self::Number => "nb-tok-number",
            Self::Comment => "nb-tok-comment",
            Self::Function => "nb-tok-function",
            Self::Operator => "nb-tok-operator",
            Self::Macro => "nb-tok-macro",
            Self::Attribute => "nb-tok-attribute",
            Self::Tag => "nb-tok-tag",
            Self::Property => "nb-tok-property",
            Self::Constant => "nb-tok-constant",
            Self::DiffAdd => "nb-tok-diff-add",
            Self::DiffDel => "nb-tok-diff-del",
            Self::DiffHunk => "nb-tok-diff-hunk",
        }
    }
}

/// A highlighted slice of a single source line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightedSpan {
    pub kind: TokenKind,
    pub text: String,
}

impl HighlightedSpan {
    pub fn new(kind: TokenKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
        }
    }
}

/// Supported language grammar families.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    Plain,
    Rust,
    JavaScript,
    TypeScript,
    Python,
    Go,
    C,
    Cpp,
    Shell,
    Json,
    Toml,
    Yaml,
    Html,
    Css,
    Sql,
    Markdown,
    Nix,
    Dockerfile,
    Diff,
}

impl Language {
    /// Canonical lowercase identifier for badges and ARIA labels.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Plain => "plaintext",
            Self::Rust => "rust",
            Self::JavaScript => "javascript",
            Self::TypeScript => "typescript",
            Self::Python => "python",
            Self::Go => "go",
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::Shell => "bash",
            Self::Json => "json",
            Self::Toml => "toml",
            Self::Yaml => "yaml",
            Self::Html => "html",
            Self::Css => "css",
            Self::Sql => "sql",
            Self::Markdown => "markdown",
            Self::Nix => "nix",
            Self::Dockerfile => "dockerfile",
            Self::Diff => "diff",
        }
    }

    /// Detect language from either an explicit language hint (e.g. `"rs"`, `"typescript"`)
    /// or a file path / basename (e.g. `"src/main.rs"`, `"Dockerfile"`, `"Cargo.toml"`).
    pub fn detect(hint_or_path: &str) -> Self {
        let trimmed = hint_or_path.trim();
        if trimmed.is_empty() {
            return Self::Plain;
        }
        let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
        let lower_base = base.to_ascii_lowercase();
        match lower_base.as_str() {
            "dockerfile" | "containerfile" => return Self::Dockerfile,
            "makefile" | "gnumakefile" | "justfile" | ".bashrc" | ".zshrc" | ".profile" => {
                return Self::Shell
            }
            "cargo.lock" => return Self::Toml,
            _ => {}
        }
        if lower_base.starts_with("dockerfile.") {
            return Self::Dockerfile;
        }
        let key = base
            .rsplit_once('.')
            .filter(|(stem, _)| !stem.is_empty())
            .map(|(_, ext)| ext.to_ascii_lowercase())
            .unwrap_or(lower_base);

        match key.as_str() {
            "rs" | "rust" => Self::Rust,
            "js" | "mjs" | "cjs" | "jsx" | "javascript" => Self::JavaScript,
            "ts" | "mts" | "cts" | "tsx" | "typescript" => Self::TypeScript,
            "py" | "pyi" | "pyw" | "python" => Self::Python,
            "go" | "golang" => Self::Go,
            "c" => Self::C,
            "h" | "hh" | "hpp" | "hxx" | "cc" | "cpp" | "cxx" | "c++" | "java" | "kt" | "kts"
            | "swift" | "cs" | "csharp" | "zig" => Self::Cpp,
            "sh" | "bash" | "zsh" | "fish" | "ksh" | "shell" | "env" => Self::Shell,
            "json" | "jsonc" | "jsonl" | "geojson" => Self::Json,
            "toml" | "ini" | "cfg" | "conf" => Self::Toml,
            "yml" | "yaml" => Self::Yaml,
            "html" | "htm" | "xhtml" | "xml" | "svg" | "vue" | "svelte" => Self::Html,
            "css" | "scss" | "sass" | "less" => Self::Css,
            "sql" | "pgsql" | "sqlite" => Self::Sql,
            "md" | "markdown" | "mdx" => Self::Markdown,
            "nix" => Self::Nix,
            "dockerfile" | "docker" => Self::Dockerfile,
            "diff" | "patch" => Self::Diff,
            _ => Self::Plain,
        }
    }
}

/// Multi-line state carried across lines while tokenizing a document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct LexState {
    /// Depth of nested `/* ... */` block comments (`> 0` means inside comment).
    block_comment_depth: u8,
    /// Multi-line triple-quoted Python string delimiter (`b'"'` or `b'\''`), or `0`.
    py_triple_quote: u8,
    /// Multi-line HTML `<!-- ... -->` comment.
    in_html_comment: bool,
}

/// Highlight an entire source string into one span vector per line.
pub fn highlight_code(lang: Language, source: &str) -> Vec<Vec<HighlightedSpan>> {
    let mut state = LexState::default();
    source
        .lines()
        .map(|line| highlight_line_with_state(lang, line, &mut state))
        .collect()
}

/// Highlight a single independent source line (ideal for diff rows or inline snippets).
pub fn highlight_line(lang: Language, line: &str) -> Vec<HighlightedSpan> {
    let mut state = LexState::default();
    highlight_line_with_state(lang, line, &mut state)
}

fn push_span(out: &mut Vec<HighlightedSpan>, kind: TokenKind, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.kind == kind
    {
        last.text.push_str(text);
        return;
    }
    out.push(HighlightedSpan::new(kind, text));
}

fn highlight_line_with_state(
    lang: Language,
    line: &str,
    state: &mut LexState,
) -> Vec<HighlightedSpan> {
    if line.is_empty() {
        return Vec::new();
    }
    match lang {
        Language::Plain => vec![HighlightedSpan::new(TokenKind::Plain, line)],
        Language::Diff => highlight_diff_line(line),
        Language::Markdown => highlight_markdown_line(line),
        Language::Dockerfile => highlight_dockerfile_line(line),
        Language::Toml => highlight_toml_line(line),
        Language::Yaml => highlight_yaml_line(line),
        Language::Json => highlight_json_line(line),
        Language::Html => highlight_html_line(line, state),
        Language::Css => highlight_css_line(line, state),
        Language::Sql => highlight_sql_line(line, state),
        Language::Python => highlight_python_line(line, state),
        Language::Shell => highlight_shell_line(line),
        Language::Nix => highlight_nix_line(line, state),
        Language::Rust
        | Language::JavaScript
        | Language::TypeScript
        | Language::Go
        | Language::C
        | Language::Cpp => highlight_c_like_line(lang, line, state),
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn scan_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn scan_number(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    if i + 1 < bytes.len()
        && bytes[i] == b'0'
        && matches!(bytes[i + 1], b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
    {
        i += 2;
        while i < bytes.len() && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
            i += 1;
        }
        return i;
    }
    while i < bytes.len()
        && (bytes[i].is_ascii_digit()
            || bytes[i] == b'_'
            || (bytes[i] == b'.' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit()))
    {
        i += 1;
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        i += 1;
        if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            i += 1;
        }
    }
    // Optional type suffix like u64, f32, usize, i32, UL
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    i
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx + 1;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i.min(s.len())
}

fn c_like_keywords(lang: Language) -> &'static [&'static str] {
    match lang {
        Language::Rust => &[
            "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
            "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
            "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait",
            "type", "unsafe", "use", "where", "while", "yield", "macro_rules",
        ],
        Language::TypeScript | Language::JavaScript => &[
            "as", "async", "await", "break", "case", "catch", "class", "const", "continue",
            "debugger", "declare", "default", "delete", "do", "else", "enum", "export", "extends",
            "finally", "for", "from", "function", "get", "if", "implements", "import", "in",
            "infer", "instanceof", "interface", "is", "keyof", "let", "namespace", "new", "of",
            "override", "private", "protected", "public", "readonly", "return", "satisfies", "set",
            "static", "super", "switch", "this", "throw", "try", "type", "typeof", "var", "void",
            "while", "with", "yield",
        ],
        Language::Go => &[
            "break", "case", "chan", "const", "continue", "default", "defer", "else",
            "fallthrough", "for", "func", "go", "goto", "if", "import", "interface", "map",
            "package", "range", "return", "select", "struct", "switch", "type", "var",
        ],
        Language::C | Language::Cpp => &[
            "alignas", "alignof", "auto", "break", "case", "catch", "class", "const", "constexpr",
            "continue", "default", "delete", "do", "else", "enum", "explicit", "extern", "final",
            "for", "friend", "goto", "if", "inline", "mutable", "namespace", "new", "noexcept",
            "operator", "override", "private", "protected", "public", "register", "return",
            "sizeof", "static", "static_cast", "struct", "switch", "template", "this", "throw",
            "try", "typedef", "typename", "union", "unsigned", "using", "virtual", "volatile",
            "while",
        ],
        _ => &[],
    }
}

fn c_like_types(lang: Language) -> &'static [&'static str] {
    match lang {
        Language::Rust => &[
            "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32",
            "i64", "i128", "isize", "f32", "f64", "String", "Vec", "Option", "Result", "Box",
            "Arc", "Rc", "HashMap", "HashSet", "BTreeMap", "BTreeSet", "Element", "Signal",
        ],
        Language::TypeScript | Language::JavaScript => &[
            "string", "number", "boolean", "symbol", "bigint", "unknown", "never", "any", "object",
            "Promise", "Array", "Record", "Map", "Set", "Partial", "Required", "Readonly", "Date",
            "Error", "Uint8Array",
        ],
        Language::Go => &[
            "any", "bool", "byte", "comparable", "complex64", "complex128", "error", "float32",
            "float64", "int", "int8", "int16", "int32", "int64", "rune", "string", "uint", "uint8",
            "uint16", "uint32", "uint64", "uintptr",
        ],
        Language::C | Language::Cpp => &[
            "void", "bool", "char", "short", "int", "long", "float", "double", "size_t", "ssize_t",
            "int8_t", "int16_t", "int32_t", "int64_t", "uint8_t", "uint16_t", "uint32_t",
            "uint64_t", "string", "vector", "unique_ptr", "shared_ptr", "optional",
        ],
        _ => &[],
    }
}

fn c_like_constants(lang: Language) -> &'static [&'static str] {
    match lang {
        Language::Rust => &["true", "false", "None", "Some", "Ok", "Err"],
        Language::TypeScript | Language::JavaScript => {
            &["true", "false", "null", "undefined", "NaN", "Infinity"]
        }
        Language::Go => &["true", "false", "nil", "iota"],
        Language::C | Language::Cpp => &["true", "false", "nullptr", "NULL"],
        _ => &[],
    }
}

fn highlight_c_like_line(
    lang: Language,
    line: &str,
    state: &mut LexState,
) -> Vec<HighlightedSpan> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    // C/C++ preprocessor directives (`#include`, `#define`, etc.)
    if matches!(lang, Language::C | Language::Cpp) {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            let lead = len - trimmed.len();
            if lead > 0 {
                push_span(&mut out, TokenKind::Plain, &line[..lead]);
            }
            push_span(&mut out, TokenKind::Attribute, trimmed);
            return out;
        }
    }

    // Rust attributes (`#[...]`, `#![...]`)
    if lang == Language::Rust {
        let trimmed = line.trim_start();
        if trimmed.starts_with("#[") || trimmed.starts_with("#![") {
            let lead = len - trimmed.len();
            if lead > 0 {
                push_span(&mut out, TokenKind::Plain, &line[..lead]);
            }
            push_span(&mut out, TokenKind::Attribute, trimmed);
            return out;
        }
    }

    let keywords = c_like_keywords(lang);
    let types = c_like_types(lang);
    let constants = c_like_constants(lang);
    let nested_comments = lang == Language::Rust;

    while i < len {
        // Active multi-line block comment
        if state.block_comment_depth > 0 {
            let start = i;
            while i < len && state.block_comment_depth > 0 {
                if nested_comments && i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    state.block_comment_depth = state.block_comment_depth.saturating_add(1);
                    i += 2;
                } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    state.block_comment_depth -= 1;
                    i += 2;
                } else {
                    i = next_char_boundary(line, i);
                }
            }
            push_span(&mut out, TokenKind::Comment, &line[start..i]);
            continue;
        }

        let b = bytes[i];

        // Line comment `//`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            push_span(&mut out, TokenKind::Comment, &line[i..]);
            break;
        }

        // Block comment start `/*`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            state.block_comment_depth = 1;
            let start = i;
            i += 2;
            while i < len && state.block_comment_depth > 0 {
                if nested_comments && i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    state.block_comment_depth = state.block_comment_depth.saturating_add(1);
                    i += 2;
                } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    state.block_comment_depth -= 1;
                    i += 2;
                } else {
                    i = next_char_boundary(line, i);
                }
            }
            push_span(&mut out, TokenKind::Comment, &line[start..i]);
            continue;
        }

        // Decorators `@...` in TypeScript/JS
        if b == b'@' && matches!(lang, Language::TypeScript | Language::JavaScript) {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            push_span(&mut out, TokenKind::Attribute, &line[start..i]);
            continue;
        }

        // Strings (`"`, `'`, `` ` ``) — for Rust, distinguish lifetimes `'a` from char `'x'`
        if b == b'"' || (b == b'`' && matches!(lang, Language::JavaScript | Language::TypeScript | Language::Go)) {
            let end = scan_quoted(bytes, i, b);
            push_span(&mut out, TokenKind::String, &line[i..end]);
            i = end;
            continue;
        }
        if b == b'\'' {
            if lang == Language::Rust {
                // Check if char literal: `'x'` or `'\n'` or `'\u{...}'`
                let is_char_lit = (i + 2 < len && bytes[i + 1] != b'\\' && bytes[i + 2] == b'\'')
                    || (i + 3 < len && bytes[i + 1] == b'\\');
                if is_char_lit {
                    let end = scan_quoted(bytes, i, b'\'');
                    push_span(&mut out, TokenKind::String, &line[i..end]);
                    i = end;
                    continue;
                }
                // Rust lifetime `'a`, `'static`
                let start = i;
                i += 1;
                while i < len && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                push_span(&mut out, TokenKind::Attribute, &line[start..i]);
                continue;
            } else {
                let end = scan_quoted(bytes, i, b'\'');
                push_span(&mut out, TokenKind::String, &line[i..end]);
                i = end;
                continue;
            }
        }

        // Numbers
        if b.is_ascii_digit() {
            let end = scan_number(bytes, i);
            push_span(&mut out, TokenKind::Number, &line[i..end]);
            i = end;
            continue;
        }

        // Identifiers, keywords, types, constants, macros, functions
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let word = &line[start..i];
            if lang == Language::Rust && i < len && bytes[i] == b'!' {
                i += 1;
                push_span(&mut out, TokenKind::Macro, &line[start..i]);
                continue;
            }
            let kind = if keywords.contains(&word) {
                TokenKind::Keyword
            } else if constants.contains(&word) {
                TokenKind::Constant
            } else if types.contains(&word) {
                TokenKind::Type
            } else if i < len && bytes[i] == b'(' {
                TokenKind::Function
            } else if word.len() >= 2
                && word.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
                && word.bytes().any(|c| c.is_ascii_uppercase())
            {
                TokenKind::Constant
            } else if word.as_bytes()[0].is_ascii_uppercase() {
                TokenKind::Type
            } else {
                TokenKind::Plain
            };
            push_span(&mut out, kind, word);
            continue;
        }

        // Operators
        if matches!(
            b,
            b'=' | b'+' | b'-' | b'*' | b'/' | b'%' | b'!' | b'<' | b'>' | b'&' | b'|' | b'^' | b'~' | b'?' | b':'
        ) {
            push_span(&mut out, TokenKind::Operator, &line[i..i + 1]);
            i += 1;
            continue;
        }

        let next = next_char_boundary(line, i);
        push_span(&mut out, TokenKind::Plain, &line[i..next]);
        i = next;
    }

    out
}

fn highlight_python_line(line: &str, state: &mut LexState) -> Vec<HighlightedSpan> {
    const PY_KEYWORDS: &[&str] = &[
        "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
        "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is",
        "lambda", "match", "case", "nonlocal", "not", "or", "pass", "raise", "return", "try",
        "while", "with", "yield",
    ];
    const PY_TYPES: &[&str] = &[
        "int", "float", "str", "bool", "bytes", "list", "dict", "set", "tuple", "object", "type",
        "Any", "Optional", "Union", "List", "Dict", "Set", "Tuple", "Callable", "Self",
    ];
    const PY_CONSTS: &[&str] = &["True", "False", "None", "self", "cls"];

    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if state.py_triple_quote != 0 {
            let q = state.py_triple_quote;
            let start = i;
            while i < len {
                if i + 2 < len && bytes[i] == q && bytes[i + 1] == q && bytes[i + 2] == q {
                    i += 3;
                    state.py_triple_quote = 0;
                    break;
                }
                i = next_char_boundary(line, i);
            }
            push_span(&mut out, TokenKind::String, &line[start..i]);
            continue;
        }

        let b = bytes[i];
        if b == b'#' {
            push_span(&mut out, TokenKind::Comment, &line[i..]);
            break;
        }
        if b == b'@' {
            let start = i;
            i += 1;
            while i < len && (is_ident_continue(bytes[i]) || bytes[i] == b'.') {
                i += 1;
            }
            push_span(&mut out, TokenKind::Attribute, &line[start..i]);
            continue;
        }
        if (b == b'"' || b == b'\'') && i + 2 < len && bytes[i + 1] == b && bytes[i + 2] == b {
            let start = i;
            i += 3;
            let mut closed = false;
            while i < len {
                if i + 2 < len && bytes[i] == b && bytes[i + 1] == b && bytes[i + 2] == b {
                    i += 3;
                    closed = true;
                    break;
                }
                i = next_char_boundary(line, i);
            }
            if !closed {
                state.py_triple_quote = b;
            }
            push_span(&mut out, TokenKind::String, &line[start..i]);
            continue;
        }
        if b == b'"' || b == b'\'' {
            let end = scan_quoted(bytes, i, b);
            push_span(&mut out, TokenKind::String, &line[i..end]);
            i = end;
            continue;
        }
        if b.is_ascii_digit() {
            let end = scan_number(bytes, i);
            push_span(&mut out, TokenKind::Number, &line[i..end]);
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let word = &line[start..i];
            let kind = if PY_KEYWORDS.contains(&word) {
                TokenKind::Keyword
            } else if PY_CONSTS.contains(&word) {
                TokenKind::Constant
            } else if PY_TYPES.contains(&word) || word.as_bytes()[0].is_ascii_uppercase() {
                TokenKind::Type
            } else if i < len && bytes[i] == b'(' {
                TokenKind::Function
            } else {
                TokenKind::Plain
            };
            push_span(&mut out, kind, word);
            continue;
        }
        let next = next_char_boundary(line, i);
        push_span(&mut out, TokenKind::Plain, &line[i..next]);
        i = next;
    }

    out
}

fn highlight_shell_line(line: &str) -> Vec<HighlightedSpan> {
    const SH_KEYWORDS: &[&str] = &[
        "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while", "until", "case",
        "esac", "function", "local", "export", "readonly", "return", "exit", "set", "unset",
        "shift", "trap", "source", "echo", "printf", "cd", "pwd", "exec",
    ];
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        let b = bytes[i];
        if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            push_span(&mut out, TokenKind::Comment, &line[i..]);
            break;
        }
        if b == b'"' || b == b'\'' {
            let end = scan_quoted(bytes, i, b);
            push_span(&mut out, TokenKind::String, &line[i..end]);
            i = end;
            continue;
        }
        if b == b'$' {
            let start = i;
            i += 1;
            if i < len && bytes[i] == b'{' {
                while i < len && bytes[i] != b'}' {
                    i += 1;
                }
                if i < len {
                    i += 1;
                }
            } else {
                while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
            }
            push_span(&mut out, TokenKind::Property, &line[start..i]);
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-') {
                i += 1;
            }
            let word = &line[start..i];
            let kind = if SH_KEYWORDS.contains(&word) {
                TokenKind::Keyword
            } else if i < len && bytes[i] == b'=' {
                TokenKind::Property
            } else {
                TokenKind::Plain
            };
            push_span(&mut out, kind, word);
            continue;
        }
        let next = next_char_boundary(line, i);
        push_span(&mut out, TokenKind::Plain, &line[i..next]);
        i = next;
    }

    out
}

fn highlight_json_line(line: &str) -> Vec<HighlightedSpan> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        let b = bytes[i];
        if b == b'"' {
            let end = scan_quoted(bytes, i, b'"');
            // Peek ahead past whitespace for `:` to distinguish object keys from string values
            let mut look = end;
            while look < len && bytes[look].is_ascii_whitespace() {
                look += 1;
            }
            let kind = if look < len && bytes[look] == b':' {
                TokenKind::Property
            } else {
                TokenKind::String
            };
            push_span(&mut out, kind, &line[i..end]);
            i = end;
            continue;
        }
        if b.is_ascii_digit() || (b == b'-' && i + 1 < len && bytes[i + 1].is_ascii_digit()) {
            let start = i;
            if b == b'-' {
                i += 1;
            }
            let end = scan_number(bytes, i);
            push_span(&mut out, TokenKind::Number, &line[start..end]);
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let word = &line[start..i];
            let kind = if matches!(word, "true" | "false" | "null") {
                TokenKind::Constant
            } else {
                TokenKind::Plain
            };
            push_span(&mut out, kind, word);
            continue;
        }
        let next = next_char_boundary(line, i);
        push_span(&mut out, TokenKind::Plain, &line[i..next]);
        i = next;
    }

    out
}

fn highlight_toml_line(line: &str) -> Vec<HighlightedSpan> {
    let mut out = Vec::new();
    let trimmed = line.trim_start();
    let lead = line.len() - trimmed.len();
    if lead > 0 {
        push_span(&mut out, TokenKind::Plain, &line[..lead]);
    }
    if trimmed.starts_with('#') {
        push_span(&mut out, TokenKind::Comment, trimmed);
        return out;
    }
    if trimmed.starts_with('[') {
        if let Some(comment_idx) = trimmed.find('#') {
            push_span(&mut out, TokenKind::Type, &trimmed[..comment_idx]);
            push_span(&mut out, TokenKind::Comment, &trimmed[comment_idx..]);
        } else {
            push_span(&mut out, TokenKind::Type, trimmed);
        }
        return out;
    }
    if let Some(eq) = trimmed.find('=') {
        push_span(&mut out, TokenKind::Property, &trimmed[..eq]);
        push_span(&mut out, TokenKind::Operator, "=");
        let rest = &trimmed[eq + 1..];
        highlight_toml_value(rest, &mut out);
        return out;
    }
    push_span(&mut out, TokenKind::Plain, trimmed);
    out
}

fn highlight_toml_value(val: &str, out: &mut Vec<HighlightedSpan>) {
    let bytes = val.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        let b = bytes[i];
        if b == b'#' {
            push_span(out, TokenKind::Comment, &val[i..]);
            break;
        }
        if b == b'"' || b == b'\'' {
            let end = scan_quoted(bytes, i, b);
            push_span(out, TokenKind::String, &val[i..end]);
            i = end;
            continue;
        }
        if b.is_ascii_digit() {
            let end = scan_number(bytes, i);
            push_span(out, TokenKind::Number, &val[i..end]);
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && (is_ident_continue(bytes[i]) || bytes[i] == b'-') {
                i += 1;
            }
            let word = &val[start..i];
            let kind = if matches!(word, "true" | "false") {
                TokenKind::Constant
            } else if i < len && bytes[i] == b'=' {
                TokenKind::Property
            } else {
                TokenKind::Plain
            };
            push_span(out, kind, word);
            continue;
        }
        let next = next_char_boundary(val, i);
        push_span(out, TokenKind::Plain, &val[i..next]);
        i = next;
    }
}

fn highlight_yaml_line(line: &str) -> Vec<HighlightedSpan> {
    let mut out = Vec::new();
    let trimmed = line.trim_start();
    let lead = line.len() - trimmed.len();
    if lead > 0 {
        push_span(&mut out, TokenKind::Plain, &line[..lead]);
    }
    if trimmed.starts_with('#') {
        push_span(&mut out, TokenKind::Comment, trimmed);
        return out;
    }
    if trimmed == "---" || trimmed == "..." {
        push_span(&mut out, TokenKind::Keyword, trimmed);
        return out;
    }
    if let Some(colon) = trimmed.find(':')
        && (colon + 1 == trimmed.len() || trimmed.as_bytes()[colon + 1].is_ascii_whitespace())
    {
        let key_part = &trimmed[..colon];
        if let Some(stripped) = key_part.strip_prefix("- ") {
            push_span(&mut out, TokenKind::Operator, "- ");
            push_span(&mut out, TokenKind::Property, stripped);
        } else {
            push_span(&mut out, TokenKind::Property, key_part);
        }
        push_span(&mut out, TokenKind::Operator, ":");
        highlight_toml_value(&trimmed[colon + 1..], &mut out);
        return out;
    }
    highlight_toml_value(trimmed, &mut out);
    out
}

fn highlight_html_line(line: &str, state: &mut LexState) -> Vec<HighlightedSpan> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if state.in_html_comment {
            if let Some(end_rel) = line[i..].find("-->") {
                let end = i + end_rel + 3;
                push_span(&mut out, TokenKind::Comment, &line[i..end]);
                state.in_html_comment = false;
                i = end;
            } else {
                push_span(&mut out, TokenKind::Comment, &line[i..]);
                break;
            }
            continue;
        }
        if line[i..].starts_with("<!--") {
            state.in_html_comment = true;
            if let Some(end_rel) = line[i + 4..].find("-->") {
                let end = i + 4 + end_rel + 3;
                push_span(&mut out, TokenKind::Comment, &line[i..end]);
                state.in_html_comment = false;
                i = end;
            } else {
                push_span(&mut out, TokenKind::Comment, &line[i..]);
                break;
            }
            continue;
        }
        if bytes[i] == b'<' {
            let start = i;
            i += 1;
            if i < len && matches!(bytes[i], b'/' | b'!' | b'?') {
                i += 1;
            }
            let name_start = i;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_' | b':'))
            {
                i += 1;
            }
            push_span(&mut out, TokenKind::Operator, &line[start..name_start]);
            push_span(&mut out, TokenKind::Tag, &line[name_start..i]);
            // Parse attributes until `>`
            while i < len && bytes[i] != b'>' {
                let b = bytes[i];
                if b == b'"' || b == b'\'' {
                    let end = scan_quoted(bytes, i, b);
                    push_span(&mut out, TokenKind::String, &line[i..end]);
                    i = end;
                } else if is_ident_start(b) {
                    let astart = i;
                    while i < len
                        && (bytes[i].is_ascii_alphanumeric()
                            || matches!(bytes[i], b'-' | b'_' | b':' | b'@'))
                    {
                        i += 1;
                    }
                    push_span(&mut out, TokenKind::Attribute, &line[astart..i]);
                } else {
                    let next = next_char_boundary(line, i);
                    push_span(&mut out, TokenKind::Plain, &line[i..next]);
                    i = next;
                }
            }
            if i < len && bytes[i] == b'>' {
                push_span(&mut out, TokenKind::Operator, ">");
                i += 1;
            }
            continue;
        }
        let next = next_char_boundary(line, i);
        push_span(&mut out, TokenKind::Plain, &line[i..next]);
        i = next;
    }

    out
}

fn highlight_css_line(line: &str, state: &mut LexState) -> Vec<HighlightedSpan> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if state.block_comment_depth > 0 {
            if let Some(end_rel) = line[i..].find("*/") {
                let end = i + end_rel + 2;
                push_span(&mut out, TokenKind::Comment, &line[i..end]);
                state.block_comment_depth = 0;
                i = end;
            } else {
                push_span(&mut out, TokenKind::Comment, &line[i..]);
                break;
            }
            continue;
        }
        let b = bytes[i];
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            state.block_comment_depth = 1;
            if let Some(end_rel) = line[i + 2..].find("*/") {
                let end = i + 2 + end_rel + 2;
                push_span(&mut out, TokenKind::Comment, &line[i..end]);
                state.block_comment_depth = 0;
                i = end;
            } else {
                push_span(&mut out, TokenKind::Comment, &line[i..]);
                break;
            }
            continue;
        }
        if b == b'@' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                i += 1;
            }
            push_span(&mut out, TokenKind::Keyword, &line[start..i]);
            continue;
        }
        if b == b'"' || b == b'\'' {
            let end = scan_quoted(bytes, i, b);
            push_span(&mut out, TokenKind::String, &line[i..end]);
            i = end;
            continue;
        }
        if b == b'#' && i + 1 < len && bytes[i + 1].is_ascii_hexdigit() {
            let start = i;
            i += 1;
            while i < len && bytes[i].is_ascii_hexdigit() {
                i += 1;
            }
            push_span(&mut out, TokenKind::Number, &line[start..i]);
            continue;
        }
        if b.is_ascii_digit() {
            let end = scan_number(bytes, i);
            push_span(&mut out, TokenKind::Number, &line[i..end]);
            i = end;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'-' || b == b'.' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_')) {
                i += 1;
            }
            let word = &line[start..i];
            let kind = if word.starts_with('.') {
                TokenKind::Type
            } else if i < len && bytes[i] == b':' {
                TokenKind::Property
            } else if i < len && bytes[i] == b'(' {
                TokenKind::Function
            } else {
                TokenKind::Plain
            };
            push_span(&mut out, kind, word);
            continue;
        }
        let next = next_char_boundary(line, i);
        push_span(&mut out, TokenKind::Plain, &line[i..next]);
        i = next;
    }

    out
}

fn highlight_sql_line(line: &str, state: &mut LexState) -> Vec<HighlightedSpan> {
    const SQL_KEYWORDS: &[&str] = &[
        "SELECT", "FROM", "WHERE", "INSERT", "INTO", "VALUES", "UPDATE", "SET", "DELETE",
        "CREATE", "TABLE", "INDEX", "ALTER", "DROP", "JOIN", "INNER", "LEFT", "RIGHT", "OUTER",
        "ON", "GROUP", "BY", "ORDER", "ASC", "DESC", "LIMIT", "OFFSET", "HAVING", "AS", "AND",
        "OR", "NOT", "IN", "IS", "NULL", "PRIMARY", "KEY", "FOREIGN", "REFERENCES", "UNIQUE",
        "DEFAULT", "CONSTRAINT", "BEGIN", "COMMIT", "ROLLBACK", "TRANSACTION", "DISTINCT", "UNION",
        "ALL", "CASE", "WHEN", "THEN", "ELSE", "END", "EXISTS", "WITH", "RECURSIVE",
    ];
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if state.block_comment_depth > 0 {
            if let Some(end_rel) = line[i..].find("*/") {
                let end = i + end_rel + 2;
                push_span(&mut out, TokenKind::Comment, &line[i..end]);
                state.block_comment_depth = 0;
                i = end;
            } else {
                push_span(&mut out, TokenKind::Comment, &line[i..]);
                break;
            }
            continue;
        }
        let b = bytes[i];
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            push_span(&mut out, TokenKind::Comment, &line[i..]);
            break;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            push_span(&mut out, TokenKind::Comment, &line[i..i + 2]);
            state.block_comment_depth = 1;
            i += 2;
            continue;
        }
        if b == b'\'' || b == b'"' {
            let end = scan_quoted(bytes, i, b);
            push_span(&mut out, TokenKind::String, &line[i..end]);
            i = end;
            continue;
        }
        if b.is_ascii_digit() {
            let end = scan_number(bytes, i);
            push_span(&mut out, TokenKind::Number, &line[i..end]);
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let word = &line[start..i];
            let upper = word.to_ascii_uppercase();
            let kind = if SQL_KEYWORDS.contains(&upper.as_str()) {
                TokenKind::Keyword
            } else if i < len && bytes[i] == b'(' {
                TokenKind::Function
            } else {
                TokenKind::Plain
            };
            push_span(&mut out, kind, word);
            continue;
        }
        let next = next_char_boundary(line, i);
        push_span(&mut out, TokenKind::Plain, &line[i..next]);
        i = next;
    }

    out
}

fn highlight_nix_line(line: &str, state: &mut LexState) -> Vec<HighlightedSpan> {
    const NIX_KEYWORDS: &[&str] = &[
        "let", "in", "with", "rec", "inherit", "if", "then", "else", "assert", "import", "or",
    ];
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if state.block_comment_depth > 0 {
            if let Some(end_rel) = line[i..].find("*/") {
                let end = i + end_rel + 2;
                push_span(&mut out, TokenKind::Comment, &line[i..end]);
                state.block_comment_depth = 0;
                i = end;
            } else {
                push_span(&mut out, TokenKind::Comment, &line[i..]);
                break;
            }
            continue;
        }
        let b = bytes[i];
        if b == b'#' {
            push_span(&mut out, TokenKind::Comment, &line[i..]);
            break;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            push_span(&mut out, TokenKind::Comment, &line[i..i + 2]);
            state.block_comment_depth = 1;
            i += 2;
            continue;
        }
        if b == b'"' {
            let end = scan_quoted(bytes, i, b'"');
            push_span(&mut out, TokenKind::String, &line[i..end]);
            i = end;
            continue;
        }
        if b.is_ascii_digit() {
            let end = scan_number(bytes, i);
            push_span(&mut out, TokenKind::Number, &line[i..end]);
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && (is_ident_continue(bytes[i]) || bytes[i] == b'-') {
                i += 1;
            }
            let word = &line[start..i];
            let kind = if NIX_KEYWORDS.contains(&word) {
                TokenKind::Keyword
            } else if matches!(word, "true" | "false" | "null") {
                TokenKind::Constant
            } else {
                TokenKind::Plain
            };
            push_span(&mut out, kind, word);
            continue;
        }
        let next = next_char_boundary(line, i);
        push_span(&mut out, TokenKind::Plain, &line[i..next]);
        i = next;
    }

    out
}

fn highlight_dockerfile_line(line: &str) -> Vec<HighlightedSpan> {
    const INSTRUCTIONS: &[&str] = &[
        "FROM", "RUN", "CMD", "LABEL", "MAINTAINER", "EXPOSE", "ENV", "ADD", "COPY", "ENTRYPOINT",
        "VOLUME", "USER", "WORKDIR", "ARG", "ONBUILD", "STOPSIGNAL", "HEALTHCHECK", "SHELL",
    ];
    let trimmed = line.trim_start();
    let lead = line.len() - trimmed.len();
    let mut out = Vec::new();
    if lead > 0 {
        push_span(&mut out, TokenKind::Plain, &line[..lead]);
    }
    if trimmed.starts_with('#') {
        push_span(&mut out, TokenKind::Comment, trimmed);
        return out;
    }
    let first_end = trimmed
        .find(|c: char| c.is_ascii_whitespace())
        .unwrap_or(trimmed.len());
    let first = &trimmed[..first_end];
    if INSTRUCTIONS.contains(&first.to_ascii_uppercase().as_str()) {
        push_span(&mut out, TokenKind::Keyword, first);
        if first_end < trimmed.len() {
            out.extend(highlight_shell_line(&trimmed[first_end..]));
        }
        return out;
    }
    out.extend(highlight_shell_line(trimmed));
    out
}

fn highlight_markdown_line(line: &str) -> Vec<HighlightedSpan> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        return vec![HighlightedSpan::new(TokenKind::Keyword, line)];
    }
    if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
        return vec![HighlightedSpan::new(TokenKind::Attribute, line)];
    }
    if trimmed.starts_with('>') {
        return vec![HighlightedSpan::new(TokenKind::Comment, line)];
    }
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let end = scan_quoted(bytes, i, b'`');
            push_span(&mut out, TokenKind::String, &line[i..end]);
            i = end;
        } else {
            let next = next_char_boundary(line, i);
            push_span(&mut out, TokenKind::Plain, &line[i..next]);
            i = next;
        }
    }
    out
}

fn highlight_diff_line(line: &str) -> Vec<HighlightedSpan> {
    if line.starts_with("@@") {
        vec![HighlightedSpan::new(TokenKind::DiffHunk, line)]
    } else if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff --git") {
        vec![HighlightedSpan::new(TokenKind::Keyword, line)]
    } else if line.starts_with('+') {
        vec![HighlightedSpan::new(TokenKind::DiffAdd, line)]
    } else if line.starts_with('-') {
        vec![HighlightedSpan::new(TokenKind::DiffDel, line)]
    } else {
        vec![HighlightedSpan::new(TokenKind::Plain, line)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_handles_extensions_basenames_and_hints() {
        assert_eq!(Language::detect("src/main.rs"), Language::Rust);
        assert_eq!(Language::detect("Dockerfile"), Language::Dockerfile);
        assert_eq!(Language::detect("docker/Dockerfile.prod"), Language::Dockerfile);
        assert_eq!(Language::detect("Cargo.toml"), Language::Toml);
        assert_eq!(Language::detect("app.tsx"), Language::TypeScript);
        assert_eq!(Language::detect("python"), Language::Python);
        assert_eq!(Language::detect("flake.nix"), Language::Nix);
        assert_eq!(Language::detect("unknown.xyz"), Language::Plain);
    }

    #[test]
    fn rust_highlighting_preserves_exact_source_and_tokens() {
        let src = "pub fn answer() -> u32 {\n    /* multi\n       line */ let x = 42u32;\n    println!(\"{x}\"); // hi\n}";
        let lines = highlight_code(Language::Rust, src);
        assert_eq!(lines.len(), 5);
        // Reconstructing text from spans must equal original line byte-for-byte
        for (orig, spans) in src.lines().zip(&lines) {
            let rebuilt: String = spans.iter().map(|s| s.text.as_str()).collect();
            assert_eq!(rebuilt, orig);
        }
        assert!(lines[0].iter().any(|s| s.kind == TokenKind::Keyword && s.text == "pub"));
        assert!(lines[0].iter().any(|s| s.kind == TokenKind::Function && s.text == "answer"));
        assert!(lines[0].iter().any(|s| s.kind == TokenKind::Type && s.text == "u32"));
        assert!(lines[1].iter().any(|s| s.kind == TokenKind::Comment));
        assert!(lines[2].iter().any(|s| s.kind == TokenKind::Comment));
        assert!(lines[2].iter().any(|s| s.kind == TokenKind::Number && s.text == "42u32"));
        assert!(lines[3].iter().any(|s| s.kind == TokenKind::Macro && s.text == "println!"));
        assert!(lines[3].iter().any(|s| s.kind == TokenKind::Comment && s.text == "// hi"));
    }

    #[test]
    fn json_distinguishes_keys_strings_numbers_and_constants() {
        let spans = highlight_line(Language::Json, r#"  "count": 12, "ok": true, "name": "abc""#);
        assert!(spans.iter().any(|s| s.kind == TokenKind::Property && s.text == "\"count\""));
        assert!(spans.iter().any(|s| s.kind == TokenKind::Number && s.text == "12"));
        assert!(spans.iter().any(|s| s.kind == TokenKind::Constant && s.text == "true"));
        assert!(spans.iter().any(|s| s.kind == TokenKind::String && s.text == "\"abc\""));
    }

    #[test]
    fn unicode_lines_never_panic_on_char_boundaries() {
        let src = "// 日本語コメント 🚀\nlet emoji = \"🦀✨\";";
        let lines = highlight_code(Language::Rust, src);
        assert_eq!(lines.len(), 2);
        for (orig, spans) in src.lines().zip(&lines) {
            let rebuilt: String = spans.iter().map(|s| s.text.as_str()).collect();
            assert_eq!(rebuilt, orig);
        }
    }

    #[test]
    fn python_triple_quoted_strings_span_lines() {
        let src = "def f():\n    \"\"\"doc\n    line 2\"\"\"\n    return 1";
        let lines = highlight_code(Language::Python, src);
        assert!(lines[1].iter().any(|s| s.kind == TokenKind::String));
        assert!(lines[2].iter().any(|s| s.kind == TokenKind::String));
        assert!(lines[3].iter().any(|s| s.kind == TokenKind::Keyword && s.text == "return"));
    }
}
