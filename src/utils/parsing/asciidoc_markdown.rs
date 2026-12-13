//! AsciiDoc → Markdown conversion for the wiki's Markdown export.
//!
//! Handles the common AsciiDoc patterns wiki pages use. Output-oriented
//! (Markdown to save), where `parsing::asciidoc` renders AsciiDoc to HTML.

use regex::Regex;
use std::sync::LazyLock;

// Regex patterns for AsciiDoc to Markdown conversion
#[allow(dead_code)]
static ASCIIDOC_HEADING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^(={1,6})\s+(.+?)(?:\s+=+)?$").expect("Invalid heading regex")
});

#[allow(dead_code)]
static ASCIIDOC_BOLD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*([^*\n]+?)\*").expect("Invalid bold regex"));

#[allow(dead_code)]
static ASCIIDOC_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"link:(https?://[^\s\[]+)\[([^\]]*)\]").expect("Invalid link regex")
});

#[allow(dead_code)]
static ASCIIDOC_IMAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"image::?([^\s\[]+)\[([^\]]*)\]").expect("Invalid image regex"));

#[allow(dead_code)]
static ASCIIDOC_CODE_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)\[source(?:,([^\]]*))?\]\s*\n----\n(.*?)\n----")
        .expect("Invalid code block regex")
});

#[allow(dead_code)]
static WIKILINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[\[([^\]|]+)(?:\|([^\]]+))?\]\]").expect("Invalid wikilink regex")
});

/// Convert AsciiDoc content to Markdown format
///
/// Handles common AsciiDoc patterns:
/// - Headings: = Title -> # Title
/// - Bold: *text* -> **text**
/// - Links: link:url[text] -> [text](url)
/// - Images: image::url[alt] -> ![alt](url)
/// - Code blocks: [source,lang]\n----\ncode\n---- -> ```lang\ncode\n```
/// - Wikilinks: [[page]] -> [page](/wiki/page)
#[allow(dead_code)]
pub fn asciidoc_to_markdown(title: &str, content: &str) -> String {
    let mut markdown = String::new();

    // Add title as H1 if provided
    if !title.is_empty() {
        markdown.push_str(&format!("# {}\n\n", title));
    }

    let mut result = content.to_string();

    // Convert code blocks first (before other transformations)
    result = ASCIIDOC_CODE_BLOCK
        .replace_all(&result, |caps: &regex::Captures| {
            let lang = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let code = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            format!("```{}\n{}\n```", lang, code)
        })
        .to_string();

    // Convert headings: = Title -> # Title
    result = ASCIIDOC_HEADING
        .replace_all(&result, |caps: &regex::Captures| {
            let level = caps.get(1).map(|m| m.as_str().len()).unwrap_or(1);
            let text = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            format!("{} {}", "#".repeat(level), text)
        })
        .to_string();

    // Convert bold: *text* -> **text**
    result = ASCIIDOC_BOLD
        .replace_all(&result, |caps: &regex::Captures| {
            let text = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            format!("**{}**", text)
        })
        .to_string();

    // Convert links: link:url[text] -> [text](url)
    result = ASCIIDOC_LINK
        .replace_all(&result, |caps: &regex::Captures| {
            let url = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let text = caps.get(2).map(|m| m.as_str()).unwrap_or(url);
            format!("[{}]({})", text, url)
        })
        .to_string();

    // Convert images: image::url[alt] -> ![alt](url)
    result = ASCIIDOC_IMAGE
        .replace_all(&result, |caps: &regex::Captures| {
            let url = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let alt = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            format!("![{}]({})", alt, url)
        })
        .to_string();

    // Convert wikilinks: [[page]] or [[page|text]] -> [text](/wiki/page)
    result = WIKILINK
        .replace_all(&result, |caps: &regex::Captures| {
            let page = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let text = caps.get(2).map(|m| m.as_str()).unwrap_or(page);
            let slug = page
                .to_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect::<String>()
                .split('-')
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("-");
            format!("[{}](/wiki/{})", text, slug)
        })
        .to_string();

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
    fn test_asciidoc_image_conversion() {
        let result = asciidoc_to_markdown("", "image::https://example.com/img.png[Alt text]");
        assert!(result.contains("![Alt text](https://example.com/img.png)"));
    }

    #[test]
    fn test_asciidoc_code_block_conversion() {
        let result = asciidoc_to_markdown("", "[source,rust]\n----\nfn main() {}\n----");
        assert!(result.contains("```rust\nfn main() {}\n```"));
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
    fn test_title_added() {
        let result = asciidoc_to_markdown("My Wiki Page", "Some content here");
        assert!(result.starts_with("# My Wiki Page\n\n"));
    }
}
