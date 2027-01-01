//! AsciiDoc → Markdown conversion for the wiki's Markdown export.
//!
//! Handles the common AsciiDoc patterns wiki pages use. Output-oriented
//! (Markdown to save), where `parsing::asciidoc` renders AsciiDoc to HTML.

use regex::Regex;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

// Regex patterns for AsciiDoc to Markdown conversion
static ASCIIDOC_HEADING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^(={1,6})\s+(.+?)(?:\s+=+)?$").expect("Invalid heading regex")
});

static ASCIIDOC_BOLD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*([^*\n]+?)\*").expect("Invalid bold regex"));

static ASCIIDOC_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"link:((?i:https?)://[^\s\[]+)\[([^\]]*)\]").expect("Invalid link regex")
});

static ASCIIDOC_IMAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"image::?((?i:https?)://[^\s\[]+)\[([^\]]*)\]").expect("Invalid image regex")
});

static ASCIIDOC_CODE_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)^\[source(?:,([^\]]*))?\][ \t]*\n----[ \t]*\n(?:(.*?)\n)?----[ \t]*$")
        .expect("Invalid code block regex")
});

static ASCIIDOC_BARE_LISTING_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)^----[ \t]*\n(?:(.*?)\n)?----[ \t]*$")
        .expect("Invalid bare listing block regex")
});

static ASCIIDOC_LITERAL_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)^\.\.\.\.[ \t]*\n(?:(.*?)\n)?\.\.\.\.[ \t]*$")
        .expect("Invalid literal block regex")
});

static ASCIIDOC_INLINE_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`[^`\n]+`").expect("Invalid inline code regex"));

static WIKILINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[\[([^\]|]+)(?:\|([^\]]+))?\]\]").expect("Invalid wikilink regex")
});

static PLACEHOLDER_NONCE: AtomicU64 = AtomicU64::new(1);

fn unique_placeholder_prefix(content: &str) -> String {
    loop {
        let n = PLACEHOLDER_NONCE.fetch_add(1, Ordering::Relaxed);
        let candidate = format!("\u{1F}NB_ADOCMD_{n:x}_");
        if !content.contains(&candidate) {
            return candidate;
        }
    }
}

fn push_placeholder(slots: &mut Vec<String>, prefix: &str, value: String) -> String {
    let idx = slots.len();
    slots.push(value);
    format!("{prefix}{idx}\u{1F}")
}

fn restore_placeholders(text: &str, prefix: &str, slots: &[String]) -> String {
    if slots.is_empty() || !text.contains(prefix) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + slots.iter().map(String::len).sum::<usize>());
    let mut rest = text;
    while let Some(pos) = rest.find(prefix) {
        out.push_str(&rest[..pos]);
        let after_prefix = &rest[pos + prefix.len()..];
        if let Some(end_marker) = after_prefix.find('\u{1F}')
            && let Ok(idx) = after_prefix[..end_marker].parse::<usize>()
            && let Some(chunk) = slots.get(idx)
        {
            out.push_str(chunk);
            rest = &after_prefix[end_marker + 1..];
            continue;
        }
        out.push_str(prefix);
        rest = after_prefix;
    }
    out.push_str(rest);
    out
}

fn format_fenced_code(lang: &str, code: &str) -> String {
    let fence = if code.contains("```") { "````" } else { "```" };
    if code.is_empty() {
        format!("{fence}{lang}\n{fence}")
    } else {
        format!("{fence}{lang}\n{code}\n{fence}")
    }
}

fn escape_markdown_link_url(url: &str) -> String {
    url.replace('(', "%28").replace(')', "%29")
}

fn escape_markdown_label(text: &str) -> String {
    text.replace(']', "\\]")
}

fn parse_image_alt(raw_attrs: &str) -> &str {
    let trimmed = raw_attrs.trim();
    if let Some(after_quote) = trimmed.strip_prefix('"')
        && let Some(close_idx) = after_quote.find('"')
    {
        return &after_quote[..close_idx];
    }
    trimmed.split(',').next().unwrap_or("").trim()
}

/// Convert AsciiDoc content to Markdown format
///
/// Handles common AsciiDoc patterns:
/// - Headings: = Title -> # Title
/// - Bold: *text* -> **text**
/// - Links: link:url[text] -> [text](url)
/// - Images: image::url[alt] -> ![alt](url) (restricted to http/https URLs)
/// - Code & literal blocks: [source,lang]\n----\ncode\n----, bare ----, and .... -> fenced code
/// - Wikilinks: [[page]] -> [page](/wiki/<nip54-slug>)
pub fn asciidoc_to_markdown(title: &str, content: &str) -> String {
    let mut markdown = String::new();

    // Add title as H1 if provided
    if !title.is_empty() {
        markdown.push_str(&format!("# {}\n\n", title));
    }

    // Normalize line endings before block matching.
    let mut result = content.replace("\r\n", "\n").replace('\r', "\n");
    let prefix = unique_placeholder_prefix(&result);
    let mut protected: Vec<String> = Vec::new();

    // Protect delimited code & literal blocks BEFORE running heading/inline/wikilink regexes.
    result = ASCIIDOC_CODE_BLOCK
        .replace_all(&result, |caps: &regex::Captures| {
            let lang_raw = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let lang = lang_raw
                .split(',')
                .next()
                .unwrap_or("")
                .trim();
            let code = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            push_placeholder(&mut protected, &prefix, format_fenced_code(lang, code))
        })
        .into_owned();

    result = ASCIIDOC_BARE_LISTING_BLOCK
        .replace_all(&result, |caps: &regex::Captures| {
            let code = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            push_placeholder(&mut protected, &prefix, format_fenced_code("", code))
        })
        .into_owned();

    result = ASCIIDOC_LITERAL_BLOCK
        .replace_all(&result, |caps: &regex::Captures| {
            let code = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            push_placeholder(&mut protected, &prefix, format_fenced_code("", code))
        })
        .into_owned();

    // Also protect inline backtick code spans from bold/link/wikilink rewrites.
    result = ASCIIDOC_INLINE_CODE
        .replace_all(&result, |caps: &regex::Captures| {
            let span = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            push_placeholder(&mut protected, &prefix, span.to_string())
        })
        .into_owned();

    // Convert headings: = Title -> # Title
    result = ASCIIDOC_HEADING
        .replace_all(&result, |caps: &regex::Captures| {
            let level = caps.get(1).map(|m| m.as_str().len()).unwrap_or(1);
            let text = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            format!("{} {}", "#".repeat(level), text)
        })
        .into_owned();

    // Convert bold: *text* -> **text**
    result = ASCIIDOC_BOLD
        .replace_all(&result, |caps: &regex::Captures| {
            let text = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            format!("**{}**", text)
        })
        .into_owned();

    // Convert links: link:url[text] -> [text](url) (empty [] falls back to url)
    result = ASCIIDOC_LINK
        .replace_all(&result, |caps: &regex::Captures| {
            let url = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let raw_text = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let label = if raw_text.trim().is_empty() {
                url
            } else {
                raw_text
            };
            format!(
                "[{}]({})",
                escape_markdown_label(label),
                escape_markdown_link_url(url)
            )
        })
        .into_owned();

    // Convert images: image::https://url[alt,attrs] -> ![alt](url)
    result = ASCIIDOC_IMAGE
        .replace_all(&result, |caps: &regex::Captures| {
            let url = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let raw_attrs = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let alt = parse_image_alt(raw_attrs);
            format!(
                "![{}]({})",
                escape_markdown_label(alt),
                escape_markdown_link_url(url)
            )
        })
        .into_owned();

    // Convert wikilinks: [[page]] or [[page|text]] -> [text](/wiki/<nip54-slug>)
    result = WIKILINK
        .replace_all(&result, |caps: &regex::Captures| {
            let page = caps.get(1).map(|m| m.as_str()).unwrap_or("").trim();
            let text = caps.get(2).map(|m| m.as_str()).unwrap_or(page).trim();
            let slug = crate::nips::nip54::normalize_wiki_dtag(page);
            if slug.is_empty() {
                return caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string();
            }
            format!("[{}](/wiki/{})", escape_markdown_label(text), slug)
        })
        .into_owned();

    // Restore protected code/literal blocks and inline code spans last.
    result = restore_placeholders(&result, &prefix, &protected);

    markdown.push_str(&result);
    markdown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_asciidoc_heading_conversion() {
        let result = asciidoc_to_markdown("", "= Title\n\n== Chapter");
        assert!(result.contains("# Title"));
        assert!(result.contains("## Chapter"));
    }

    #[test]
    fn test_asciidoc_bold_conversion() {
        let result = asciidoc_to_markdown("", "This is *bold* text");
        assert!(result.contains("**bold**"));
    }

    #[test]
    fn test_asciidoc_link_conversion() {
        let result = asciidoc_to_markdown("", "Check link:https://example.com[Example]");
        assert!(result.contains("[Example](https://example.com)"));
    }

    #[test]
    fn test_asciidoc_empty_link_text_uses_url() {
        let result = asciidoc_to_markdown("", "Visit link:https://example.com/path[] now");
        assert!(
            result.contains("[https://example.com/path](https://example.com/path)"),
            "got: {result}"
        );
    }

    #[test]
    fn test_asciidoc_image_conversion() {
        let result = asciidoc_to_markdown("", "image::https://example.com/img.png[Alt text]");
        assert!(result.contains("![Alt text](https://example.com/img.png)"));
    }

    #[test]
    fn test_asciidoc_image_strips_attrs_escapes_and_restricts_scheme() {
        let attrs = asciidoc_to_markdown(
            "",
            "image::https://example.com/a(1).png[My Alt,width=300,height=200]",
        );
        assert_eq!(attrs, "![My Alt](https://example.com/a%281%29.png)");

        let unsafe_js = asciidoc_to_markdown("", "image::javascript:alert(1)[boom]");
        assert!(!unsafe_js.contains("![boom](javascript:"), "got: {unsafe_js}");

        let unsafe_data = asciidoc_to_markdown("", "image::data:text/html,<script>x</script>[d]");
        assert!(!unsafe_data.contains("![d](data:"), "got: {unsafe_data}");

        let unsafe_file = asciidoc_to_markdown("", "image::file:///etc/passwd[f]");
        assert!(!unsafe_file.contains("![f](file:"), "got: {unsafe_file}");
    }

    #[test]
    fn test_asciidoc_code_block_conversion() {
        let result = asciidoc_to_markdown("", "[source,rust]\n----\nfn main() {}\n----");
        assert!(result.contains("```rust\nfn main() {}\n```"));
    }

    #[test]
    fn test_asciidoc_code_and_literal_blocks_protected_from_transforms_and_crlf() {
        let src = concat!(
            "[source,rust,linenums]\r\n",
            "----\r\n",
            "== not a heading\r\n",
            "let x = a * b * c;\r\n",
            "let y = \"[[not_a_wiki]]\";\r\n",
            "----\r\n\r\n",
            "----\r\n",
            "= bare listing *not bold*\r\n",
            "----\r\n\r\n",
            "....\r\n",
            "== literal *not bold* [[nope]]\r\n",
            "....\r\n\r\n",
            "Outside *bold* and `a * b * c`.\r\n",
        );
        let result = asciidoc_to_markdown("", src);
        assert!(
            result.contains("```rust\n== not a heading\nlet x = a * b * c;\nlet y = \"[[not_a_wiki]]\";\n```"),
            "source block corrupted: {result}"
        );
        assert!(
            result.contains("```\n= bare listing *not bold*\n```"),
            "bare listing corrupted: {result}"
        );
        assert!(
            result.contains("```\n== literal *not bold* [[nope]]\n```"),
            "literal block corrupted: {result}"
        );
        assert!(result.contains("Outside **bold** and `a * b * c`."), "got: {result}");
    }

    #[test]
    fn test_wikilink_conversion() {
        let result = asciidoc_to_markdown("", "See [[Bitcoin]] for more info");
        assert!(result.contains("[Bitcoin](/wiki/bitcoin)"));
    }

    #[test]
    fn test_wikilink_with_text_conversion() {
        let result = asciidoc_to_markdown("", "Learn about [[Bitcoin|digital gold]]");
        assert!(result.contains("[digital gold](/wiki/bitcoin)"));
    }

    #[test]
    fn test_wikilink_preserves_unicode_nip54_slug() {
        let result = asciidoc_to_markdown("", "Read [[日本語 記事]] and [[Café]]");
        assert!(result.contains("[日本語 記事](/wiki/日本語-記事)"), "got: {result}");
        assert!(result.contains("[Café](/wiki/café)"), "got: {result}");
    }

    #[test]
    fn test_title_added() {
        let result = asciidoc_to_markdown("My Wiki Page", "Some content here");
        assert!(result.starts_with("# My Wiki Page\n\n"));
    }
}
