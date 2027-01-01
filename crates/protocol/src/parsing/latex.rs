//! Currency-safe LaTeX extraction and MathML Core AST / sanitized HTML rendering.
//!
//! Powered by `pulldown-latex` (MIT), this module produces two safe outputs:
//! 1. [`MathMlNode`] — a closed, strictly typed presentation MathML AST limited
//!    to the exact 26 valid-namespace MathML Core elements supported by
//!    `dioxus-html 0.7.10`, enabling native RSX MathML rendering with ZERO
//!    `dangerous_inner_html`.
//! 2. [`render_latex_to_sanitized_mathml_html`] — `ammonia`-sanitized MathML
//!    HTML for long-form Markdown/Djot articles.
//!
//! Security guarantees:
//! - Strict closed tag enum (`MathMlTag`) — no `<script>`, `<svg>`, `<iframe>`,
//!   `<annotation-xml>`, `<maction>`, or `<menclose>`.
//! - `<mmultiscripts>` (which carries a lowercase namespace bug in
//!   `dioxus-html 0.7.10`) is cleanly degraded to `<msubsup>` or `<mrow>`.
//! - Strict closed attribute enum (`MathMlAttr`) with value validation — ZERO
//!   `style`, `href`, `xlink:href`, or `on*` event handler attributes.
//! - Bounded input length (`MAX_LATEX_LEN`), AST nesting depth (`MAX_AST_DEPTH`),
//!   and total AST node count (`MAX_AST_NODES`).

use pulldown_latex::config::{DisplayMode, RenderConfig};
use pulldown_latex::{Parser, Storage, push_mathml};
use std::fmt;

/// Maximum accepted LaTeX formula byte length.
pub const MAX_LATEX_LEN: usize = 4096;
/// Maximum allowed MathML element nesting depth.
const MAX_AST_DEPTH: usize = 64;
/// Maximum allowed total nodes in a parsed MathML AST.
const MAX_AST_NODES: usize = 2048;

/// Exact 26 valid-namespace presentation MathML Core elements verified against
/// `dioxus-html 0.7.10` (`elements.rs`).
///
/// Intentionally excludes:
/// - `mmultiscripts` (has lowercase `"http://www.w3.org/1998/math/mathml"`
///   namespace in `dioxus-html 0.7.10` — degraded cleanly to `Msubsup`/`Mrow`)
/// - `mprescripts` (only valid inside `mmultiscripts`)
/// - `annotation-xml` (excluded for HTML5/MathML mXSS safety)
/// - `menclose` (deprecated in MathML Core and absent from `dioxus-html 0.7.10`
///   — degraded cleanly to `Mrow`)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MathMlTag {
    Math,
    Mrow,
    Mi,
    Mn,
    Mo,
    Mtext,
    Mspace,
    Mfrac,
    Msqrt,
    Mroot,
    Msup,
    Msub,
    Msubsup,
    Munder,
    Mover,
    Munderover,
    Mtable,
    Mtr,
    Mtd,
    Mstyle,
    Merror,
    Mpadded,
    Mphantom,
    Ms,
    Semantics,
    Annotation,
}

impl MathMlTag {
    /// Canonical lowercase MathML tag name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Math => "math",
            Self::Mrow => "mrow",
            Self::Mi => "mi",
            Self::Mn => "mn",
            Self::Mo => "mo",
            Self::Mtext => "mtext",
            Self::Mspace => "mspace",
            Self::Mfrac => "mfrac",
            Self::Msqrt => "msqrt",
            Self::Mroot => "mroot",
            Self::Msup => "msup",
            Self::Msub => "msub",
            Self::Msubsup => "msubsup",
            Self::Munder => "munder",
            Self::Mover => "mover",
            Self::Munderover => "munderover",
            Self::Mtable => "mtable",
            Self::Mtr => "mtr",
            Self::Mtd => "mtd",
            Self::Mstyle => "mstyle",
            Self::Merror => "merror",
            Self::Mpadded => "mpadded",
            Self::Mphantom => "mphantom",
            Self::Ms => "ms",
            Self::Semantics => "semantics",
            Self::Annotation => "annotation",
        }
    }

    /// Parse a lowercase tag name into a sanctioned [`MathMlTag`].
    pub fn from_tag_name(name: &str) -> Option<Self> {
        match name {
            "math" => Some(Self::Math),
            "mrow" => Some(Self::Mrow),
            "mi" => Some(Self::Mi),
            "mn" => Some(Self::Mn),
            "mo" => Some(Self::Mo),
            "mtext" => Some(Self::Mtext),
            "mspace" => Some(Self::Mspace),
            "mfrac" => Some(Self::Mfrac),
            "msqrt" => Some(Self::Msqrt),
            "mroot" => Some(Self::Mroot),
            "msup" => Some(Self::Msup),
            "msub" => Some(Self::Msub),
            "msubsup" => Some(Self::Msubsup),
            "munder" => Some(Self::Munder),
            "mover" => Some(Self::Mover),
            "munderover" => Some(Self::Munderover),
            "mtable" => Some(Self::Mtable),
            "mtr" => Some(Self::Mtr),
            "mtd" => Some(Self::Mtd),
            "mstyle" => Some(Self::Mstyle),
            "merror" => Some(Self::Merror),
            "mpadded" => Some(Self::Mpadded),
            "mphantom" => Some(Self::Mphantom),
            "ms" => Some(Self::Ms),
            "semantics" => Some(Self::Semantics),
            "annotation" => Some(Self::Annotation),
            _ => None,
        }
    }

    /// All 26 sanctioned MathML Core tag names (shared with the `ammonia` sanitizer).
    pub const ALL_NAMES: &'static [&'static str] = &[
        "math",
        "mrow",
        "mi",
        "mn",
        "mo",
        "mtext",
        "mspace",
        "mfrac",
        "msqrt",
        "mroot",
        "msup",
        "msub",
        "msubsup",
        "munder",
        "mover",
        "munderover",
        "mtable",
        "mtr",
        "mtd",
        "mstyle",
        "merror",
        "mpadded",
        "mphantom",
        "ms",
        "semantics",
        "annotation",
    ];
}

/// Strictly allowlisted MathML presentation attributes.
///
/// Explicitly omits `style`, `href`, `xlink:href`, and all `on*` event handlers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MathMlAttr {
    Display,
    Mathvariant,
    Stretchy,
    Symmetric,
    Largeop,
    Movablelimits,
    Fence,
    Separator,
    Lspace,
    Rspace,
    Minsize,
    Maxsize,
    Linethickness,
    Columnalign,
    Rowalign,
    Columnspan,
    Rowspan,
    Scriptlevel,
    Displaystyle,
    Accent,
    Accentunder,
    Width,
    Height,
    Depth,
    Voffset,
    Encoding,
    Class,
}

impl MathMlAttr {
    /// Canonical lowercase HTML/MathML attribute name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Display => "display",
            Self::Mathvariant => "mathvariant",
            Self::Stretchy => "stretchy",
            Self::Symmetric => "symmetric",
            Self::Largeop => "largeop",
            Self::Movablelimits => "movablelimits",
            Self::Fence => "fence",
            Self::Separator => "separator",
            Self::Lspace => "lspace",
            Self::Rspace => "rspace",
            Self::Minsize => "minsize",
            Self::Maxsize => "maxsize",
            Self::Linethickness => "linethickness",
            Self::Columnalign => "columnalign",
            Self::Rowalign => "rowalign",
            Self::Columnspan => "columnspan",
            Self::Rowspan => "rowspan",
            Self::Scriptlevel => "scriptlevel",
            Self::Displaystyle => "displaystyle",
            Self::Accent => "accent",
            Self::Accentunder => "accentunder",
            Self::Width => "width",
            Self::Height => "height",
            Self::Depth => "depth",
            Self::Voffset => "voffset",
            Self::Encoding => "encoding",
            Self::Class => "class",
        }
    }

    /// Safe MathML presentation classes emitted by `pulldown-latex` environments.
    pub const ALLOWED_CLASSES: &'static [&'static str] = &[
        "menv-alignlike",
        "menv-align",
        "menv-with-eqn",
        "menv-arraylike",
        "menv-cells-left",
        "menv-cells-right",
        "menv-cases",
        "menv-multline",
        "menv-hline",
        "menv-hdashline",
        "menv-nonumber",
        "menv-left-solid",
        "menv-left-dashed",
        "menv-right-solid",
        "menv-right-dashed",
        "menv-border-only",
        "cell-left",
        "cell-right",
        "mop-negated",
        "small",
    ];

    /// Parse and strictly validate an attribute name + value pair for `tag`.
    pub fn parse_validated(tag: MathMlTag, name: &str, value: &str) -> Option<(Self, String)> {
        let trimmed = value.trim();
        let attr = match name {
            "display" if tag == MathMlTag::Math => Self::Display,
            "mathvariant" if tag == MathMlTag::Mi => Self::Mathvariant,
            "stretchy" if tag == MathMlTag::Mo => Self::Stretchy,
            "symmetric" if tag == MathMlTag::Mo => Self::Symmetric,
            "largeop" if tag == MathMlTag::Mo => Self::Largeop,
            "movablelimits" if tag == MathMlTag::Mo => Self::Movablelimits,
            "fence" if tag == MathMlTag::Mo => Self::Fence,
            "separator" if tag == MathMlTag::Mo => Self::Separator,
            "lspace" if matches!(tag, MathMlTag::Mo | MathMlTag::Mpadded) => Self::Lspace,
            "rspace" if tag == MathMlTag::Mo => Self::Rspace,
            "minsize" if tag == MathMlTag::Mo => Self::Minsize,
            "maxsize" if tag == MathMlTag::Mo => Self::Maxsize,
            "linethickness" if tag == MathMlTag::Mfrac => Self::Linethickness,
            "columnalign"
                if matches!(tag, MathMlTag::Mtable | MathMlTag::Mtr | MathMlTag::Mtd) =>
            {
                Self::Columnalign
            }
            "rowalign" if matches!(tag, MathMlTag::Mtable | MathMlTag::Mtr | MathMlTag::Mtd) => {
                Self::Rowalign
            }
            "columnspan" if tag == MathMlTag::Mtd => Self::Columnspan,
            "rowspan" if tag == MathMlTag::Mtd => Self::Rowspan,
            "scriptlevel" => Self::Scriptlevel,
            "displaystyle" => Self::Displaystyle,
            "accent" if matches!(tag, MathMlTag::Mover | MathMlTag::Munderover) => Self::Accent,
            "accentunder" if matches!(tag, MathMlTag::Munder | MathMlTag::Munderover) => {
                Self::Accentunder
            }
            "width" if matches!(tag, MathMlTag::Mspace | MathMlTag::Mpadded) => Self::Width,
            "height" if matches!(tag, MathMlTag::Mspace | MathMlTag::Mpadded) => Self::Height,
            "depth" if matches!(tag, MathMlTag::Mspace | MathMlTag::Mpadded) => Self::Depth,
            "voffset" if tag == MathMlTag::Mpadded => Self::Voffset,
            "encoding" if matches!(tag, MathMlTag::Annotation | MathMlTag::Semantics) => {
                Self::Encoding
            }
            "class" => Self::Class,
            _ => return None,
        };

        let validated = match attr {
            Self::Display => match trimmed {
                "inline" | "block" => trimmed.to_string(),
                _ => return None,
            },
            Self::Mathvariant => match trimmed {
                "normal" => "normal".to_string(),
                _ => return None,
            },
            Self::Stretchy
            | Self::Symmetric
            | Self::Largeop
            | Self::Movablelimits
            | Self::Fence
            | Self::Separator
            | Self::Displaystyle
            | Self::Accent
            | Self::Accentunder => match trimmed {
                "true" | "false" => trimmed.to_string(),
                _ => return None,
            },
            Self::Columnalign => {
                let tokens: Vec<&str> = trimmed
                    .split_whitespace()
                    .filter(|t| matches!(*t, "left" | "center" | "right"))
                    .collect();
                if tokens.is_empty() {
                    return None;
                }
                tokens.join(" ")
            }
            Self::Rowalign => {
                let tokens: Vec<&str> = trimmed
                    .split_whitespace()
                    .filter(|t| matches!(*t, "top" | "bottom" | "center" | "baseline" | "axis"))
                    .collect();
                if tokens.is_empty() {
                    return None;
                }
                tokens.join(" ")
            }
            Self::Columnspan | Self::Rowspan => {
                let n: u8 = trimmed.parse().ok()?;
                if (1..=64).contains(&n) {
                    n.to_string()
                } else {
                    return None;
                }
            }
            Self::Scriptlevel => {
                let n: i8 = trimmed.parse().ok()?;
                if (-2..=4).contains(&n) {
                    n.to_string()
                } else {
                    return None;
                }
            }
            Self::Lspace
            | Self::Rspace
            | Self::Minsize
            | Self::Maxsize
            | Self::Linethickness
            | Self::Width
            | Self::Height
            | Self::Depth
            | Self::Voffset => {
                if is_safe_math_dimension(trimmed) {
                    trimmed.to_string()
                } else {
                    return None;
                }
            }
            Self::Encoding => {
                if trimmed == "application/x-tex" {
                    trimmed.to_string()
                } else {
                    return None;
                }
            }
            Self::Class => {
                let kept: Vec<&str> = trimmed
                    .split_whitespace()
                    .filter(|tok| Self::ALLOWED_CLASSES.contains(tok))
                    .collect();
                if kept.is_empty() {
                    return None;
                }
                kept.join(" ")
            }
        };

        Some((attr, validated))
    }
}

/// Safe MathML AST node rendered directly to native Dioxus RSX MathML elements
/// or serialized to sanitized HTML.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MathMlNode {
    Element {
        tag: MathMlTag,
        attrs: Vec<(MathMlAttr, String)>,
        children: Vec<MathMlNode>,
    },
    Text(String),
}

/// A segmented slice of prose text or extracted LaTeX formula.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MathSegment {
    Text(String),
    Math { tex: String, display: bool },
}

/// Byte-offset span of a detected currency-safe LaTeX expression in an input string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MathSpan {
    pub start: usize,
    pub end: usize,
    pub tex: String,
    pub display: bool,
}

/// Validate a MathML length/dimension token (e.g. `"0"`, `"0.1667em"`, `"1.2em"`, `"2pt"`, `"0.5mu"`, `"-0.1667em"`).
fn is_safe_math_dimension(val: &str) -> bool {
    if val.is_empty() || val.len() > 24 {
        return false;
    }
    let rest = val.strip_prefix(['+', '-']).unwrap_or(val);
    let mut digits_before = 0usize;
    let mut digits_after = 0usize;
    let mut saw_dot = false;
    let mut unit_start = rest.len();

    for (idx, b) in rest.bytes().enumerate() {
        if b.is_ascii_digit() {
            if saw_dot {
                digits_after += 1;
            } else {
                digits_before += 1;
            }
        } else if b == b'.' && !saw_dot {
            saw_dot = true;
        } else {
            unit_start = idx;
            break;
        }
    }

    if digits_before == 0 && digits_after == 0 {
        return false;
    }
    let unit = &rest[unit_start..];
    matches!(
        unit,
        "" | "em" | "ex" | "px" | "pt" | "pc" | "mm" | "cm" | "in" | "mu" | "%"
    )
}

/// Returns true when the byte at `pos` is preceded by an odd number of backslashes.
fn is_escaped(bytes: &[u8], pos: usize) -> bool {
    let mut count = 0usize;
    let mut i = pos;
    while i > 0 {
        i -= 1;
        if bytes[i] == b'\\' {
            count += 1;
        } else {
            break;
        }
    }
    !count.is_multiple_of(2)
}

/// Return the char immediately before byte index `pos` in `s`, if any.
fn prev_char(s: &str, pos: usize) -> Option<char> {
    s[..pos].chars().next_back()
}

/// Return the char starting at byte index `pos` in `s`, if any.
fn next_char(s: &str, pos: usize) -> Option<char> {
    s[pos..].chars().next()
}

/// Heuristic filter rejecting currency phrases that accidentally appear between two `$` signs.
fn is_currency_false_positive(inner: &str) -> bool {
    let trimmed = inner.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_LATEX_LEN {
        return true;
    }
    // Pure whitespace or starts with a digit followed by English words without any math operators
    // (e.g. "$50 dollars$" or "$100 per month$").
    if trimmed.as_bytes()[0].is_ascii_digit() {
        let has_math_signal = trimmed.bytes().any(|b| {
            matches!(
                b,
                b'\\' | b'^' | b'_' | b'=' | b'+' | b'-' | b'*' | b'/' | b'<' | b'>' | b'{' | b'}'
                    | b'|' | b'~'
            )
        });
        let has_space_and_alpha =
            trimmed.bytes().any(|b| b.is_ascii_whitespace()) && trimmed.bytes().any(|b| b.is_ascii_alphabetic());
        if has_space_and_alpha && !has_math_signal {
            return true;
        }
    }
    false
}

/// Find the byte offset past a fenced code block starting at line-start `pos`
/// (with 3+ backticks or 3+ tildes). Returns `None` if `pos` is not a fence start.
fn skip_fenced_code_block(input: &str, pos: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    // Fenced blocks only start at the start of the string or right after `\n`.
    if pos > 0 && bytes[pos - 1] != b'\n' {
        return None;
    }
    let mut i = pos;
    let mut spaces = 0usize;
    while i < bytes.len() && bytes[i] == b' ' && spaces < 3 {
        i += 1;
        spaces += 1;
    }
    if i >= bytes.len() || !matches!(bytes[i], b'`' | b'~') {
        return None;
    }
    let fence_ch = bytes[i];
    let mut fence_len = 0usize;
    while i < bytes.len() && bytes[i] == fence_ch {
        i += 1;
        fence_len += 1;
    }
    if fence_len < 3 {
        return None;
    }
    // Info string for backtick fences cannot contain backticks.
    let line_end = input[i..].find('\n').map_or(input.len(), |off| i + off + 1);
    if fence_ch == b'`' && input[i..line_end].contains('`') {
        return None;
    }

    // Advance line by line until matching closing fence or EOF.
    let mut cursor = line_end;
    while cursor < bytes.len() {
        let next_line_end = input[cursor..]
            .find('\n')
            .map_or(input.len(), |off| cursor + off + 1);
        let line = &input[cursor..next_line_end];
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let leading_spaces = trimmed.bytes().take_while(|&b| b == b' ').count();
        if leading_spaces <= 3 {
            let after_spaces = &trimmed[leading_spaces..];
            let run = after_spaces.bytes().take_while(|&b| b == fence_ch).count();
            if run >= fence_len && after_spaces[run..].trim().is_empty() {
                return Some(next_line_end);
            }
        }
        cursor = next_line_end;
    }
    Some(input.len())
}

/// Find the byte offset past an inline backtick code span starting at `pos`.
fn skip_inline_code_span(input: &str, pos: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    if bytes.get(pos) != Some(&b'`') {
        return None;
    }
    let mut run = 0usize;
    while pos + run < bytes.len() && bytes[pos + run] == b'`' {
        run += 1;
    }
    let mut i = pos + run;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let mut close_run = 0usize;
            while i + close_run < bytes.len() && bytes[i + close_run] == b'`' {
                close_run += 1;
            }
            if close_run == run {
                return Some(i + close_run);
            }
            i += close_run;
        } else {
            i += 1;
        }
    }
    // Unclosed backtick run: skip just the opening backticks.
    Some(pos + run)
}

/// Extract currency-safe inline `$...$` and display `$$...$$` math spans from `input`.
///
/// Guarantees:
/// - Never matches inside fenced code blocks (`` ``` `` / `~~~`) or inline `` `code` ``.
/// - Never matches escaped `\$`.
/// - Never misfires on currency amounts (`$5`, `$10 and $20`, `$100/mo`, `$5-$10`,
///   `($5) to ($10)`), cashtags (`$USD`, `$BTC and $ETH`, `$BTC/$USD`), or
///   alphanumeric-adjacent `$` (`US$10`).
pub fn extract_math_spans(input: &str) -> Vec<MathSpan> {
    if !input.contains('$') {
        return Vec::new();
    }

    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut spans = Vec::new();
    let mut i = 0usize;

    while i < len {
        // 1. Skip fenced code blocks at line starts.
        if (i == 0 || bytes[i - 1] == b'\n')
            && let Some(next_i) = skip_fenced_code_block(input, i)
        {
            i = next_i;
            continue;
        }

        // 2. Skip inline backtick code spans.
        if bytes[i] == b'`'
            && let Some(next_i) = skip_inline_code_span(input, i)
        {
            i = next_i;
            continue;
        }

        if bytes[i] != b'$' || is_escaped(bytes, i) {
            i += 1;
            continue;
        }

        // Count consecutive `$` signs.
        let mut dollar_run = 0usize;
        while i + dollar_run < len && bytes[i + dollar_run] == b'$' {
            dollar_run += 1;
        }

        // 3+ consecutive `$` (e.g. `$$$`) are never valid TeX math delimiters.
        if dollar_run >= 3 {
            i += dollar_run;
            continue;
        }

        if dollar_run == 2 {
            // Display math `$$...$$`.
            let inner_start = i + 2;
            let mut j = inner_start;
            let mut found_close = None;
            while j + 1 < len {
                if bytes[j] == b'$' && bytes[j + 1] == b'$' && !is_escaped(bytes, j) {
                    // Reject if part of `$$$` or immediately followed by an ASCII digit
                    // (e.g. `$$50 and $$60`).
                    let after_close = j + 2;
                    let trailing_dollar = bytes.get(after_close) == Some(&b'$');
                    let trailing_digit = bytes
                        .get(after_close)
                        .is_some_and(|b| b.is_ascii_digit());
                    if !trailing_dollar && !trailing_digit {
                        found_close = Some(j);
                        break;
                    }
                    // Skip past the whole run of `$`.
                    while j < len && bytes[j] == b'$' {
                        j += 1;
                    }
                    continue;
                }
                j += 1;
            }
            if let Some(close_idx) = found_close {
                let raw_inner = &input[inner_start..close_idx];
                let tex = raw_inner.trim();
                if !tex.is_empty() && tex.len() <= MAX_LATEX_LEN && !is_currency_false_positive(tex) {
                    spans.push(MathSpan {
                        start: i,
                        end: close_idx + 2,
                        tex: tex.to_string(),
                        display: true,
                    });
                    i = close_idx + 2;
                    continue;
                }
            }
            i += 2;
            continue;
        }

        // Single `$` — currency-safe inline math `$...$`.
        // Left boundary: must not immediately follow an alphanumeric character or `$`.
        if let Some(prev) = prev_char(input, i)
            && (prev.is_alphanumeric() || prev == '$')
        {
            i += 1;
            continue;
        }

        let inner_start = i + 1;
        // Immediate character after opening `$` must exist and must not be whitespace or `$`.
        let Some(first_inner) = next_char(input, inner_start) else {
            break;
        };
        if first_inner.is_whitespace() || first_inner == '$' {
            i += 1;
            continue;
        }

        // Scan to the matching closing single `$` on the same line.
        let mut j = inner_start;
        let mut found_close = None;
        while j < len {
            let b = bytes[j];
            if b == b'\n' || b == b'\r' {
                break;
            }
            // Do not cross an inline code span inside candidate inline math.
            if b == b'`' {
                break;
            }
            if b == b'$' && !is_escaped(bytes, j) {
                // Reject `$$` as a closing delimiter for inline `$`.
                if bytes.get(j + 1) == Some(&b'$') {
                    break;
                }
                // Closing `$` must NOT be preceded by whitespace.
                let prev_ws = prev_char(input, j).is_none_or(char::is_whitespace);
                // Closing `$` must NOT be followed by alphanumeric or `$`
                // (prevents `$5-$10`, `$BTC/$USD`, `$10+$20`, `$5($10)`).
                let next_alnum = next_char(input, j + 1)
                    .is_some_and(|c| c.is_alphanumeric() || c == '$');
                if !prev_ws && !next_alnum {
                    found_close = Some(j);
                    break;
                }
                // This `$` is currency/cashtag, not a valid closing delimiter — abort this candidate
                // so `$5 and $10` does not jump across `$10` to a later `$`.
                break;
            }
            j += 1;
        }

        if let Some(close_idx) = found_close {
            let raw_inner = &input[inner_start..close_idx];
            if !is_currency_false_positive(raw_inner) {
                spans.push(MathSpan {
                    start: i,
                    end: close_idx + 1,
                    tex: raw_inner.to_string(),
                    display: false,
                });
                i = close_idx + 1;
                continue;
            }
        }
        i += 1;
    }

    spans
}

/// Split `input` into alternating plain [`MathSegment::Text`] and currency-safe
/// [`MathSegment::Math`] segments.
pub fn split_text_and_math(input: &str) -> Vec<MathSegment> {
    let spans = extract_math_spans(input);
    if spans.is_empty() {
        return if input.is_empty() {
            Vec::new()
        } else {
            vec![MathSegment::Text(input.to_string())]
        };
    }

    let mut out = Vec::with_capacity(spans.len() * 2 + 1);
    let mut cursor = 0usize;
    for span in spans {
        if span.start > cursor {
            out.push(MathSegment::Text(input[cursor..span.start].to_string()));
        }
        out.push(MathSegment::Math {
            tex: span.tex,
            display: span.display,
        });
        cursor = span.end;
    }
    if cursor < input.len() {
        out.push(MathSegment::Text(input[cursor..].to_string()));
    }
    out
}

/// Alias for [`split_text_and_math`] returning the ordered text/math segments.
pub fn extract_math_segments(input: &str) -> Vec<MathSegment> {
    split_text_and_math(input)
}

/// Wrapper around `pulldown_latex::ParserError` that XML-escapes error text so
/// `pulldown_latex::push_mathml` never writes unescaped `<` or `&` into `<merror><mtext>`.
#[derive(Debug)]
struct EscapedLatexError(String);

impl fmt::Display for EscapedLatexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EscapedLatexError {}

fn escape_xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn decode_xml_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';')
            && semi <= 12
        {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{00A0}'),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Tags whose entire subtree must be dropped if ever encountered during MathML AST construction.
fn is_forbidden_subtree_tag(tag_lower: &str) -> bool {
    matches!(
        tag_lower,
        "script" | "style" | "iframe" | "object" | "embed" | "svg" | "annotation-xml" | "maction"
    )
}

/// Degrade a `<mmultiscripts>` child list into `<msubsup>` (when it is a simple
/// base + post-sub + post-sup without `<mprescripts>`) or `<mrow>`.
fn degrade_mmultiscripts(children: Vec<MathMlNode>, saw_prescripts: bool) -> MathMlNode {
    if !saw_prescripts && children.len() == 3 {
        MathMlNode::Element {
            tag: MathMlTag::Msubsup,
            attrs: Vec::new(),
            children,
        }
    } else {
        MathMlNode::Element {
            tag: MathMlTag::Mrow,
            attrs: Vec::new(),
            children,
        }
    }
}

/// Open frame tracked while converting raw MathML markup into a closed [`MathMlNode`] AST.
struct OpenFrame {
    raw_name: String,
    tag: MathMlTag,
    attrs: Vec<(MathMlAttr, String)>,
    children: Vec<MathMlNode>,
    is_mmultiscripts: bool,
    saw_prescripts: bool,
}

/// Parse a raw MathML Core string into a strictly sanitized [`MathMlNode`] tree.
///
/// Tolerates `pulldown-latex 0.8.0`'s missing-space attribute quirk
/// (`stretchy="true"minsize="1.2em"`), degrades `<mmultiscripts>` and
/// `<menclose>`, drops forbidden subtrees, enforces `MAX_AST_DEPTH` /
/// `MAX_AST_NODES`, and strips all non-allowlisted attributes.
pub(crate) fn parse_raw_mathml_to_ast(raw: &str, display: bool) -> MathMlNode {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut stack: Vec<OpenFrame> = Vec::new();
    let mut roots: Vec<MathMlNode> = Vec::new();
    let mut node_count = 0usize;
    let mut forbidden_depth = 0usize;

    let push_child = |stack: &mut Vec<OpenFrame>, roots: &mut Vec<MathMlNode>, node: MathMlNode| {
        if let Some(top) = stack.last_mut() {
            top.children.push(node);
        } else {
            roots.push(node);
        }
    };

    while i < len && node_count < MAX_AST_NODES {
        if bytes[i] != b'<' {
            let start = i;
            while i < len && bytes[i] != b'<' {
                i += 1;
            }
            if forbidden_depth == 0 {
                let text = decode_xml_entities(&raw[start..i]);
                if !text.is_empty() {
                    node_count += 1;
                    push_child(&mut stack, &mut roots, MathMlNode::Text(text));
                }
            }
            continue;
        }

        // Handle `</tag>` closing tag.
        if i + 1 < len && bytes[i + 1] == b'/' {
            let name_start = i + 2;
            let mut j = name_start;
            while j < len && bytes[j] != b'>' {
                j += 1;
            }
            let close_name = raw[name_start..j].trim().to_ascii_lowercase();
            i = (j + 1).min(len);

            if forbidden_depth > 0 {
                if is_forbidden_subtree_tag(&close_name) {
                    forbidden_depth -= 1;
                }
                continue;
            }

            if matches!(close_name.as_str(), "mprescripts" | "none") {
                continue;
            }

            // Pop matching open frame (recovering gracefully from malformed nesting).
            if let Some(match_idx) = stack.iter().rposition(|f| f.raw_name == close_name) {
                while stack.len() > match_idx {
                    if let Some(frame) = stack.pop() {
                        let node = if frame.is_mmultiscripts {
                            degrade_mmultiscripts(frame.children, frame.saw_prescripts)
                        } else {
                            MathMlNode::Element {
                                tag: frame.tag,
                                attrs: frame.attrs,
                                children: frame.children,
                            }
                        };
                        push_child(&mut stack, &mut roots, node);
                    }
                }
            }
            continue;
        }

        // Ignore XML comments / processing instructions (`<!--`, `<?`, `<!`).
        if i + 1 < len && matches!(bytes[i + 1], b'!' | b'?') {
            if raw[i..].starts_with("<!--") {
                i = raw[i + 4..]
                    .find("-->")
                    .map_or(len, |off| i + 4 + off + 3);
            } else {
                i = raw[i..].find('>').map_or(len, |off| i + off + 1);
            }
            continue;
        }

        // Opening or self-closing tag `<name ...>` / `<name ... />`.
        let name_start = i + 1;
        let mut j = name_start;
        while j < len && !bytes[j].is_ascii_whitespace() && !matches!(bytes[j], b'>' | b'/') {
            j += 1;
        }
        let raw_name = raw[name_start..j].to_ascii_lowercase();
        if raw_name.is_empty() {
            i += 1;
            continue;
        }

        // Parse attributes until `>` or `/>`.
        let mut raw_attrs: Vec<(String, String)> = Vec::new();
        let mut self_closing = false;
        while j < len {
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= len {
                break;
            }
            if bytes[j] == b'>' {
                j += 1;
                break;
            }
            if bytes[j] == b'/' && bytes.get(j + 1) == Some(&b'>') {
                self_closing = true;
                j += 2;
                break;
            }
            let attr_start = j;
            while j < len && !bytes[j].is_ascii_whitespace() && !matches!(bytes[j], b'=' | b'>' | b'/') {
                j += 1;
            }
            let attr_name = raw[attr_start..j].to_ascii_lowercase();
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let attr_val = if j < len && bytes[j] == b'=' {
                j += 1;
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < len && matches!(bytes[j], b'"' | b'\'') {
                    let quote = bytes[j];
                    j += 1;
                    let val_start = j;
                    while j < len && bytes[j] != quote {
                        j += 1;
                    }
                    let val = decode_xml_entities(&raw[val_start..j]);
                    if j < len {
                        j += 1;
                    }
                    val
                } else {
                    let val_start = j;
                    while j < len && !bytes[j].is_ascii_whitespace() && !matches!(bytes[j], b'>' | b'/') {
                        j += 1;
                    }
                    decode_xml_entities(&raw[val_start..j])
                }
            } else {
                String::new()
            };
            if !attr_name.is_empty() {
                raw_attrs.push((attr_name, attr_val));
            }
        }
        i = j;

        if forbidden_depth > 0 {
            if !self_closing && is_forbidden_subtree_tag(&raw_name) {
                forbidden_depth += 1;
            }
            continue;
        }

        if is_forbidden_subtree_tag(&raw_name) {
            if !self_closing {
                forbidden_depth += 1;
            }
            continue;
        }

        if raw_name == "mprescripts" {
            if let Some(top) = stack.last_mut() {
                top.saw_prescripts = true;
            }
            continue;
        }
        if raw_name == "none" {
            continue;
        }

        let is_mmultiscripts = raw_name == "mmultiscripts";
        let parsed_tag = MathMlTag::from_tag_name(&raw_name);
        // Degrades `menclose` and any unrecognized MathML tag cleanly into `mrow`.
        let tag = parsed_tag.unwrap_or(MathMlTag::Mrow);

        let validated_attrs: Vec<(MathMlAttr, String)> = if is_mmultiscripts || parsed_tag.is_none() {
            Vec::new()
        } else {
            raw_attrs
                .into_iter()
                .filter_map(|(k, v)| MathMlAttr::parse_validated(tag, &k, &v))
                .collect()
        };

        node_count += 1;
        if self_closing || stack.len() >= MAX_AST_DEPTH {
            let node = MathMlNode::Element {
                tag,
                attrs: validated_attrs,
                children: Vec::new(),
            };
            push_child(&mut stack, &mut roots, node);
        } else {
            stack.push(OpenFrame {
                raw_name,
                tag,
                attrs: validated_attrs,
                children: Vec::new(),
                is_mmultiscripts,
                saw_prescripts: false,
            });
        }
    }

    // Close any unclosed frames gracefully.
    while let Some(frame) = stack.pop() {
        let node = if frame.is_mmultiscripts {
            degrade_mmultiscripts(frame.children, frame.saw_prescripts)
        } else {
            MathMlNode::Element {
                tag: frame.tag,
                attrs: frame.attrs,
                children: frame.children,
            }
        };
        push_child(&mut stack, &mut roots, node);
    }

    if roots.len() == 1
        && matches!(roots[0], MathMlNode::Element { tag: MathMlTag::Math, .. })
    {
        return roots.pop().unwrap();
    }

    MathMlNode::Element {
        tag: MathMlTag::Math,
        attrs: vec![(
            MathMlAttr::Display,
            if display { "block" } else { "inline" }.to_string(),
        )],
        children: roots,
    }
}

/// Build an `<math><merror><mtext>...</mtext></merror></math>` fallback node.
fn mathml_error_fallback(display: bool, message: &str) -> MathMlNode {
    MathMlNode::Element {
        tag: MathMlTag::Math,
        attrs: vec![(
            MathMlAttr::Display,
            if display { "block" } else { "inline" }.to_string(),
        )],
        children: vec![MathMlNode::Element {
            tag: MathMlTag::Merror,
            attrs: Vec::new(),
            children: vec![MathMlNode::Element {
                tag: MathMlTag::Mtext,
                attrs: Vec::new(),
                children: vec![MathMlNode::Text(message.to_string())],
            }],
        }],
    }
}

/// Parse a LaTeX math expression into a safe, closed [`MathMlNode`] AST using
/// `pulldown-latex`.
///
/// Malformed LaTeX never panics: errors render gracefully as `<merror><mtext>`
/// nodes while preserving any valid surrounding tokens.
pub fn parse_latex_to_mathml(tex: &str, display: bool) -> MathMlNode {
    let trimmed = tex.trim();
    if trimmed.is_empty() {
        return MathMlNode::Element {
            tag: MathMlTag::Math,
            attrs: vec![(
                MathMlAttr::Display,
                if display { "block" } else { "inline" }.to_string(),
            )],
            children: Vec::new(),
        };
    }
    if trimmed.len() > MAX_LATEX_LEN {
        return mathml_error_fallback(display, "LaTeX expression exceeds maximum length");
    }

    let storage = Storage::new();
    let parser = Parser::new(trimmed, &storage)
        .map(|res| res.map_err(|e| EscapedLatexError(escape_xml_text(&e.to_string()))));
    let config = RenderConfig {
        display_mode: if display {
            DisplayMode::Block
        } else {
            DisplayMode::Inline
        },
        annotation: None,
        xml: false,
        ..RenderConfig::default()
    };

    let mut raw_mathml = String::with_capacity(trimmed.len().saturating_mul(4).max(64));
    if push_mathml(&mut raw_mathml, parser, config).is_err() {
        return mathml_error_fallback(display, trimmed);
    }

    parse_raw_mathml_to_ast(&raw_mathml, display)
}

/// Serialize a [`MathMlNode`] tree into strictly XML-escaped presentation MathML HTML.
pub fn serialize_mathml_node(node: &MathMlNode) -> String {
    fn write_node(node: &MathMlNode, out: &mut String) {
        match node {
            MathMlNode::Text(text) => out.push_str(&escape_xml_text(text)),
            MathMlNode::Element {
                tag,
                attrs,
                children,
            } => {
                let name = tag.as_str();
                out.push('<');
                out.push_str(name);
                for (attr, val) in attrs {
                    out.push(' ');
                    out.push_str(attr.as_str());
                    out.push_str("=\"");
                    out.push_str(&escape_xml_text(val));
                    out.push('"');
                }
                out.push('>');
                for child in children {
                    write_node(child, out);
                }
                out.push_str("</");
                out.push_str(name);
                out.push('>');
            }
        }
    }

    let mut out = String::with_capacity(128);
    write_node(node, &mut out);
    out
}

/// Render LaTeX to a styled wrapper + presentation MathML fragment for insertion
/// into Markdown/Djot HTML pipelines BEFORE their final `ammonia` sanitization pass.
pub(crate) fn render_latex_to_mathml_html(tex: &str, display: bool) -> String {
    let ast = parse_latex_to_mathml(tex, display);
    let mathml = serialize_mathml_node(&ast);
    if display {
        format!(r#"<div class="nb-math-block">{mathml}</div>"#)
    } else {
        format!(r#"<span class="nb-math-inline">{mathml}</span>"#)
    }
}

/// Render a LaTeX math expression into strictly `ammonia`-sanitized MathML HTML
/// safe for `INNER_HTML_SANCTIONED` long-form article viewers.
pub fn render_latex_to_sanitized_mathml_html(tex: &str, display: bool) -> String {
    let raw = render_latex_to_mathml_html(tex, display);
    crate::parsing::markdown::sanitize_html_with_options(&raw, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect_tags(node: &MathMlNode, out: &mut Vec<MathMlTag>) {
        if let MathMlNode::Element { tag, children, .. } = node {
            out.push(*tag);
            for child in children {
                collect_tags(child, out);
            }
        }
    }

    fn collect_text(node: &MathMlNode, out: &mut String) {
        match node {
            MathMlNode::Text(t) => out.push_str(t),
            MathMlNode::Element { children, .. } => {
                for child in children {
                    collect_text(child, out);
                }
            }
        }
    }

    #[test]
    fn currency_and_cashtags_never_trigger_math_extraction() {
        let false_positives = [
            "Coffee costs $5 today",
            "Tickets are $10 and $20 at the door",
            "Hosting is $100/mo or $200/yr",
            "Priced in $USD only",
            "Watching $BTC and $USD charts",
            "Pair $BTC/$USD broke out",
            "Range is $5-$10 per item",
            "Between ($5) and ($10) total",
            "US$10 to US$20 shipping",
            r"Escaped \$x^2\$ stays text",
            "Inline code `$x^2$` stays text",
            "```\n$$x^2 + y^2 = z^2$$\n```",
            "~~~tex\n$E = mc^2$\n~~~",
            "Three dollars $$$not math$$$",
            "Double dollar $$50 and $$60",
            "Price is $50 dollars$ total",
            "Spaced $ x + y $ is not math",
        ];

        for sample in false_positives {
            let spans = extract_math_spans(sample);
            assert!(
                spans.is_empty(),
                "false positive math match in {sample:?}: {spans:?}"
            );
            let segments = split_text_and_math(sample);
            assert_eq!(segments, vec![MathSegment::Text(sample.to_string())]);
        }
    }

    #[test]
    fn extracts_inline_and_display_math_cleanly() {
        let input = "Einstein showed $E = mc^2$ and also:\n$$\nx = \\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}\n$$\nDone ($a + b$).";
        let segments = split_text_and_math(input);
        assert_eq!(
            segments,
            vec![
                MathSegment::Text("Einstein showed ".to_string()),
                MathSegment::Math {
                    tex: "E = mc^2".to_string(),
                    display: false,
                },
                MathSegment::Text(" and also:\n".to_string()),
                MathSegment::Math {
                    tex: r"x = \frac{-b \pm \sqrt{b^2 - 4ac}}{2a}".to_string(),
                    display: true,
                },
                MathSegment::Text("\nDone (".to_string()),
                MathSegment::Math {
                    tex: "a + b".to_string(),
                    display: false,
                },
                MathSegment::Text(").".to_string()),
            ]
        );
    }

    #[test]
    fn parses_quadratic_formula_into_mathml_ast() {
        let ast = parse_latex_to_mathml(r"x = \frac{-b \pm \sqrt{b^2 - 4ac}}{2a}", true);
        let mut tags = Vec::new();
        collect_tags(&ast, &mut tags);
        assert_eq!(tags.first(), Some(&MathMlTag::Math));
        assert!(tags.contains(&MathMlTag::Mfrac), "expected mfrac in {tags:?}");
        assert!(tags.contains(&MathMlTag::Msqrt), "expected msqrt in {tags:?}");
        assert!(tags.contains(&MathMlTag::Msup), "expected msup in {tags:?}");
        assert!(tags.contains(&MathMlTag::Mi));
        assert!(tags.contains(&MathMlTag::Mn));
        assert!(tags.contains(&MathMlTag::Mo));
    }

    #[test]
    fn parses_fractions_and_matrices() {
        let frac = parse_latex_to_mathml(r"\frac{1}{2}", false);
        let mut frac_tags = Vec::new();
        collect_tags(&frac, &mut frac_tags);
        assert!(frac_tags.contains(&MathMlTag::Mfrac));

        let matrix = parse_latex_to_mathml(r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}", true);
        let mut mat_tags = Vec::new();
        collect_tags(&matrix, &mut mat_tags);
        assert!(mat_tags.contains(&MathMlTag::Mtable), "expected mtable in {mat_tags:?}");
        assert!(mat_tags.contains(&MathMlTag::Mtr), "expected mtr in {mat_tags:?}");
        assert!(mat_tags.contains(&MathMlTag::Mtd), "expected mtd in {mat_tags:?}");
        let mut text = String::new();
        collect_text(&matrix, &mut text);
        assert!(text.contains('a') && text.contains('d'));
    }

    #[test]
    fn malformed_latex_degrades_gracefully_without_panicking() {
        let ast = parse_latex_to_mathml(r"\frac{1}{ + \unknowncommand{<script>alert(1)</script>}", false);
        let html = serialize_mathml_node(&ast);
        assert!(html.starts_with("<math"));
        assert!(!html.contains("<script"));
        assert!(
            html.contains("<merror>"),
            "malformed LaTeX should emit safe merror node, got: {html}"
        );
    }

    #[test]
    fn mmultiscripts_and_menclose_degrade_cleanly_and_strip_unsafe_attrs() {
        let raw_post = r#"<math display="inline"><mmultiscripts style="color:red" onclick="alert(1)"><mi href="javascript:alert(1)">X</mi><mn>1</mn><mn>2</mn></mmultiscripts></math>"#;
        let ast_post = parse_raw_mathml_to_ast(raw_post, false);
        let html_post = serialize_mathml_node(&ast_post);
        assert!(!html_post.contains("mmultiscripts"));
        assert!(html_post.contains("<msubsup>"));
        assert!(!html_post.contains("style="));
        assert!(!html_post.contains("onclick"));
        assert!(!html_post.contains("href="));

        let raw_pre = r#"<math display="inline"><mmultiscripts><mi>X</mi><mprescripts/><mn>0</mn><mn>1</mn></mmultiscripts><menclose notation="box"><mi>y</mi></menclose><script>alert(1)</script></math>"#;
        let ast_pre = parse_raw_mathml_to_ast(raw_pre, false);
        let html_pre = serialize_mathml_node(&ast_pre);
        assert!(!html_pre.contains("mmultiscripts"));
        assert!(!html_pre.contains("mprescripts"));
        assert!(!html_pre.contains("menclose"));
        assert!(!html_pre.contains("script"));
        assert!(!html_pre.contains("alert(1)"));
        assert!(html_pre.contains("<mrow>"));
    }

    #[test]
    fn sanitized_mathml_html_survives_ammonia_without_unsafe_attrs() {
        let html = render_latex_to_sanitized_mathml_html(r"\sum_{i=1}^{n} \frac{1}{i^2}", true);
        assert!(html.contains("<div class=\"nb-math-block\">"), "got: {html}");
        assert!(html.contains("<math display=\"block\">"), "got: {html}");
        assert!(html.contains("<mfrac>"), "got: {html}");
        assert!(!html.contains("style="));
        assert!(!html.contains("onclick"));
        assert!(!html.contains("href="));
    }

    #[test]
    fn handles_pulldown_latex_adjacent_delimiter_attributes() {
        // Verifies tolerance for `stretchy="true"minsize="1.2em"` (no space between attrs).
        let ast = parse_latex_to_mathml(r"\bigl( x + y \bigr)", false);
        let html = serialize_mathml_node(&ast);
        assert!(html.contains("minsize=\"1.2em\""), "got: {html}");
        assert!(html.contains("maxsize=\"1.2em\""), "got: {html}");
    }
}
