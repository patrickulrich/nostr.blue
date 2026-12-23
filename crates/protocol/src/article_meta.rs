/// Utilities for extracting metadata and clean excerpts from NIP-23 article events.
use nostr::event::Event;
use pulldown_cmark::{Event as MdEvent, Options, Parser, Tag, TagEnd};

/// Extract the article title from tags, with fallback.
pub fn get_title(event: &Event) -> String {
    event
        .tags
        .iter()
        .find(|tag| tag.kind() == "title")
        .and_then(|tag| tag.content())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "Untitled Article".to_string())
}

/// Extract the article summary/description from tags.
pub fn get_summary(event: &Event) -> Option<String> {
    event
        .tags
        .iter()
        .find(|tag| tag.kind() == "summary")
        .and_then(|tag| tag.content())
        .map(|s| s.to_string())
}

/// Extract the article cover image URL from tags.
pub fn get_image(event: &Event) -> Option<String> {
    event
        .tags
        .iter()
        .find(|tag| tag.kind() == "image")
        .and_then(|tag| tag.content())
        .map(|s| s.to_string())
}

/// Extract the published_at timestamp from tags.
/// Falls back to event created_at if not present.
pub fn get_published_at(event: &Event) -> u64 {
    event
        .tags
        .iter()
        .find(|tag| tag.kind() == "published_at")
        .and_then(|tag| tag.content())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_else(|| event.created_at.as_secs())
}

/// Returns `Some(created_at)` when the addressable article was meaningfully
/// updated after its original `published_at` timestamp (at least 1 hour later).
pub fn updated_at_worth_showing(published_at: u64, created_at: u64) -> Option<u64> {
    if created_at > published_at.saturating_add(3600) {
        Some(created_at)
    } else {
        None
    }
}

/// Extract hashtags (`t` tags) from the event.
pub fn get_hashtags(event: &Event) -> Vec<String> {
    event.tags.hashtags().map(|s| s.to_string()).collect()
}

/// Extract the article identifier (`d` tag).
/// Required for NIP-23 addressable articles.
pub fn get_identifier(event: &Event) -> Option<String> {
    event.tags.identifier().map(|s| s.to_string())
}

/// Normalize heading / title text into lowercase words stripped of inline Markdown emphasis.
fn normalized_heading_words(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '*' | '_' | '`' | '~'))
        .collect::<String>()
        .split_whitespace()
        .map(|w| w.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Strip an opening ATX `# Title` or `## Title` line from `markdown` when its
/// normalized wording duplicates the NIP-23 `title` tag, preventing double H1 headers.
pub fn strip_leading_matching_title<'a>(markdown: &'a str, title: &str) -> &'a str {
    let target = normalized_heading_words(title);
    if target.is_empty() {
        return markdown;
    }
    let trimmed_bom = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    let mut offset = 0usize;
    for (idx, ch) in trimmed_bom.char_indices() {
        if !ch.is_whitespace() {
            offset = idx;
            break;
        }
        offset = trimmed_bom.len();
    }
    if offset >= trimmed_bom.len() {
        return markdown;
    }
    let rest = &trimmed_bom[offset..];
    let (first_line, after_line) = match rest.find('\n') {
        Some(nl) => (&rest[..nl], &rest[nl + 1..]),
        None => (rest, ""),
    };
    let line = first_line.trim_end();
    let heading_body = if let Some(h) = line.strip_prefix("# ") {
        h
    } else if let Some(h) = line.strip_prefix("#\t") {
        h
    } else if let Some(h) = line.strip_prefix("## ") {
        h
    } else if let Some(h) = line.strip_prefix("##\t") {
        h
    } else {
        return markdown;
    };
    // Strip optional ATX closing `#` sequence preceded by whitespace.
    let heading_body = heading_body
        .trim_end_matches('#')
        .trim_end();
    if normalized_heading_words(heading_body) == target {
        after_line.trim_start_matches(['\r', '\n'])
    } else {
        markdown
    }
}

fn is_noise_token(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("nostr:")
        || lower.starts_with("nevent1")
        || lower.starts_with("note1")
        || lower.starts_with("naddr1")
        || lower.starts_with("npub1")
        || lower.starts_with("nprofile1")
}

/// Count prose words in Markdown content, excluding URLs, Nostr bech32 tokens, and image alt text.
pub fn word_count(content: &str) -> usize {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_FOOTNOTES);
    options.insert(Options::ENABLE_TASKLISTS);
    let parser = Parser::new_ext(content, options);
    let mut image_depth = 0usize;
    let mut count = 0usize;
    for event in parser {
        match event {
            MdEvent::Start(Tag::Image { .. }) => image_depth += 1,
            MdEvent::End(TagEnd::Image) => image_depth = image_depth.saturating_sub(1),
            MdEvent::Text(text) | MdEvent::Code(text) if image_depth == 0 => {
                count += text
                    .split_whitespace()
                    .filter(|tok| !is_noise_token(tok))
                    .count();
            }
            _ => {}
        }
    }
    count
}

/// Calculate estimated read time in minutes based on word count.
/// Uses 200 words per minute as the reading speed.
pub fn calculate_read_time(content: &str) -> usize {
    let words = word_count(content);
    let minutes = (words as f64 / 200.0).ceil() as usize;
    minutes.max(1)
}

/// Extract a clean plain-text standfirst/excerpt from Markdown content for cards.
///
/// Strips Markdown syntax, duplicate leading title headings, images, fenced code blocks,
/// footnote definitions, tables, and raw URLs / Nostr bech32 strings.
pub fn extract_plain_excerpt(content: &str, title: Option<&str>, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let body = match title {
        Some(t) => strip_leading_matching_title(content, t),
        None => content,
    };
    let mut options = Options::empty();
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_FOOTNOTES);
    options.insert(Options::ENABLE_TASKLISTS);
    let parser = Parser::new_ext(body, options);

    let mut skip_depth = 0usize;
    let mut out = String::new();
    let mut need_space = false;

    for event in parser {
        match event {
            MdEvent::Start(
                Tag::Image { .. }
                | Tag::CodeBlock(_)
                | Tag::FootnoteDefinition(_)
                | Tag::Table(_),
            ) => {
                skip_depth += 1;
            }
            MdEvent::End(
                TagEnd::Image | TagEnd::CodeBlock | TagEnd::FootnoteDefinition | TagEnd::Table,
            ) => {
                skip_depth = skip_depth.saturating_sub(1);
            }
            MdEvent::Text(text) | MdEvent::Code(text) if skip_depth == 0 => {
                for tok in text.split_whitespace() {
                    if is_noise_token(tok) {
                        continue;
                    }
                    if need_space && !out.is_empty() {
                        out.push(' ');
                    }
                    out.push_str(tok);
                    need_space = true;
                    if out.chars().count() > max_chars.saturating_add(48) {
                        break;
                    }
                }
            }
            MdEvent::SoftBreak
            | MdEvent::HardBreak
            | MdEvent::End(
                TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item | TagEnd::BlockQuote(_),
            ) if skip_depth == 0 && !out.is_empty() => {
                need_space = true;
            }
            _ => {}
        }
        if out.chars().count() > max_chars.saturating_add(48) {
            break;
        }
    }

    let trimmed = out.trim();
    let char_count = trimmed.chars().count();
    if char_count <= max_chars {
        trimmed.to_string()
    } else {
        let truncated: String = trimmed.chars().take(max_chars).collect();
        if let Some(last_space) = truncated.rfind(' ') {
            let cut = truncated[..last_space].trim_end_matches([',', ';', ':', '-', '—']);
            format!("{cut}…")
        } else {
            format!("{truncated}…")
        }
    }
}

/// Generate a preview of the content (first N characters, character-aware).
pub fn get_content_preview(content: &str, max_chars: usize) -> String {
    let char_count = content.chars().count();
    if char_count <= max_chars {
        content.to_string()
    } else {
        let truncated: String = content.chars().take(max_chars).collect();
        if let Some(last_space) = truncated.rfind(' ') {
            format!("{}...", &truncated[..last_space])
        } else {
            format!("{}...", truncated)
        }
    }
}

/// Get the article coordinate in the format `kind:pubkey:identifier`.
/// Returns `None` if the article doesn't have a valid identifier.
pub fn get_coordinate(event: &Event) -> Option<String> {
    let identifier = get_identifier(event)?;
    Some(format!(
        "{}:{}:{}",
        event.kind.as_u16(),
        event.pubkey.to_hex(),
        identifier
    ))
}

/// Convert coordinate to `naddr` (NIP-19 format) with optional relay hints.
pub fn coordinate_to_naddr(
    kind: u16,
    pubkey: &str,
    identifier: &str,
    relays: Vec<String>,
) -> Result<String, String> {
    use nostr::prelude::*;
    use nostr::types::url::RelayUrl;
    let pk = PublicKey::from_hex(pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let coord = Coordinate::new(Kind::from(kind), pk).identifier(identifier);
    let relay_urls: Result<Vec<RelayUrl>, _> =
        relays.into_iter().map(|r| RelayUrl::parse(&r)).collect();
    let relay_urls = relay_urls.map_err(|e| format!("Invalid relay URL: {}", e))?;
    let nip19_coord = Nip19Coordinate::new(coord, relay_urls);
    nip19_coord
        .to_bech32()
        .map_err(|e| format!("Failed to encode naddr: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_calculate_read_time() {
        assert_eq!(calculate_read_time(""), 1);
        assert_eq!(calculate_read_time(&"word ".repeat(200)), 1);
        assert_eq!(calculate_read_time(&"word ".repeat(400)), 2);
        assert_eq!(calculate_read_time(&"word ".repeat(250)), 2);
    }

    #[test]
    fn test_get_content_preview() {
        let short = "Short content";
        assert_eq!(get_content_preview(short, 100), "Short content");
        let long = "This is a very long piece of content that should be truncated";
        let preview = get_content_preview(long, 30);
        assert!(preview.len() <= 33);
        assert!(preview.ends_with("..."));
    }

    #[test]
    fn strip_leading_matching_title_deduplicates_matching_h1_and_h2() {
        let md = "# **Nostr** Essays\n\nOpening paragraph here.";
        assert_eq!(
            strip_leading_matching_title(md, "Nostr Essays"),
            "Opening paragraph here."
        );
        let md_h2 = "\n\n## Nostr Essays ##\n\nSecond paragraph.";
        assert_eq!(
            strip_leading_matching_title(md_h2, "nostr essays"),
            "Second paragraph."
        );
        let different = "# Introduction\n\nBody text.";
        assert_eq!(
            strip_leading_matching_title(different, "Nostr Essays"),
            different
        );
    }

    #[test]
    fn extract_plain_excerpt_strips_markdown_images_code_and_urls() {
        let md = r#"# My Great Essay

![Cover](https://example.com/cover.jpg)

This is **bold** prose with a [clean link](https://example.com) and nostr:nevent1qqqqqqqqqqqqqqqqqqqqqqqqqqq.

```rust
fn secret() {}
```

Second sentence continues smoothly."#;
        let excerpt = extract_plain_excerpt(md, Some("My Great Essay"), 200);
        assert!(!excerpt.contains("My Great Essay"), "{excerpt}");
        assert!(!excerpt.contains("Cover"), "{excerpt}");
        assert!(!excerpt.contains("https://"), "{excerpt}");
        assert!(!excerpt.contains("nevent1"), "{excerpt}");
        assert!(!excerpt.contains("fn secret"), "{excerpt}");
        assert!(excerpt.contains("This is bold prose with a clean link"), "{excerpt}");
        assert!(excerpt.contains("Second sentence continues smoothly."), "{excerpt}");
    }

    #[test]
    fn updated_at_worth_showing_respects_one_hour_threshold() {
        assert_eq!(updated_at_worth_showing(1_000, 1_000), None);
        assert_eq!(updated_at_worth_showing(1_000, 4_600), None);
        assert_eq!(updated_at_worth_showing(1_000, 4_601), Some(4_601));
    }
}
