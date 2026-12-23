//! Pure-Rust OPML 2.0 import and export for podcast subscriptions.
//!
//! - Parses nested `<outline>` groups and folder names (`category`).
//! - Handles single/double quoted attributes, case-insensitive attribute names,
//!   and standard XML entity references (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`,
//!   numeric `&#...;` / `&#x...;`).
//! - Skips `music` / `musicL` feeds on both import and export so OPML stays
//!   cleanly scoped to podcast RSS subscriptions.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpmlFeed {
    pub title: String,
    pub xml_url: String,
    pub html_url: Option<String>,
    pub category: Option<String>,
    pub medium: Option<String>,
}

/// Parse OPML 1.0/2.0 XML into a deduplicated list of podcast feeds.
/// Entries explicitly tagged `medium="music"` or `medium="musicL"` are skipped.
pub fn parse_opml(xml: &str) -> Result<Vec<OpmlFeed>, String> {
    let trimmed = xml.trim();
    if trimmed.is_empty() {
        return Err("OPML content is empty".to_string());
    }
    if !trimmed.to_ascii_lowercase().contains("<opml")
        && !trimmed.to_ascii_lowercase().contains("<outline")
    {
        return Err("Input does not look like an OPML document".to_string());
    }

    let mut feeds = Vec::new();
    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut category_stack: Vec<String> = Vec::new();

    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        // Skip XML comments <!-- ... -->
        if trimmed[i..].starts_with("<!--") {
            if let Some(end) = trimmed[i + 4..].find("-->") {
                i += 4 + end + 3;
            } else {
                break;
            }
            continue;
        }
        let Some(tag_end) = find_tag_end(trimmed, i + 1) else {
            break;
        };
        let raw_tag = trimmed[i + 1..tag_end].trim();
        i = tag_end + 1;

        if raw_tag.is_empty() || raw_tag.starts_with('?') || raw_tag.starts_with('!') {
            continue;
        }
        if let Some(closing) = raw_tag.strip_prefix('/') {
            let name = closing.trim().to_ascii_lowercase();
            if name == "outline" {
                category_stack.pop();
            }
            continue;
        }

        let self_closing = raw_tag.ends_with('/');
        let inner = if self_closing {
            raw_tag[..raw_tag.len() - 1].trim()
        } else {
            raw_tag
        };

        let mut split_idx = inner.len();
        for (idx, ch) in inner.char_indices() {
            if ch.is_ascii_whitespace() {
                split_idx = idx;
                break;
            }
        }
        let tag_name = inner[..split_idx].to_ascii_lowercase();
        if tag_name != "outline" {
            continue;
        }
        let attrs = parse_xml_attributes(&inner[split_idx..]);

        let xml_url = get_attr_ci(&attrs, "xmlurl").map(|s| s.trim().to_string());
        let title = get_attr_ci(&attrs, "title")
            .or_else(|| get_attr_ci(&attrs, "text"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let html_url = get_attr_ci(&attrs, "htmlurl")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let medium = get_attr_ci(&attrs, "medium")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let outline_type = get_attr_ci(&attrs, "type").map(|s| s.trim().to_ascii_lowercase());

        if let Some(url) = xml_url.filter(|u| {
            u.starts_with("http://") || u.starts_with("https://")
        }) {
            let is_music = medium
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("music") || m == "musicL")
                || outline_type
                    .as_deref()
                    .is_some_and(|t| t == "music" || t == "musicl");
            if !is_music {
                let dedup_key = url.trim_end_matches('/').to_ascii_lowercase();
                if seen_urls.insert(dedup_key) {
                    feeds.push(OpmlFeed {
                        title: title.unwrap_or_else(|| url.clone()),
                        xml_url: url,
                        html_url,
                        category: category_stack.last().cloned(),
                        medium,
                    });
                }
            }
            if !self_closing {
                // Non-self-closing feed outline still needs a stack frame so its closing tag pops cleanly.
                category_stack.push(String::new());
            }
        } else if !self_closing {
            let folder = title.unwrap_or_default();
            category_stack.push(folder);
        }
    }

    // Normalize empty folder categories to None.
    for feed in &mut feeds {
        if feed.category.as_deref().is_some_and(str::is_empty) {
            feed.category = None;
        }
    }

    Ok(feeds)
}

/// Export podcast feeds as a valid UTF-8 OPML 2.0 XML document.
/// Automatically skips any `music` / `musicL` entries.
pub fn export_opml(title: &str, feeds: &[OpmlFeed]) -> String {
    let mut out = String::with_capacity(256 + feeds.len() * 140);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<opml version=\"2.0\">\n");
    out.push_str("  <head>\n");
    out.push_str("    <title>");
    out.push_str(&escape_xml(title));
    out.push_str("</title>\n");
    out.push_str("  </head>\n");
    out.push_str("  <body>\n");

    let mut seen: HashSet<String> = HashSet::new();
    for feed in feeds {
        if feed
            .medium
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case("music") || m == "musicL")
        {
            continue;
        }
        let url = feed.xml_url.trim();
        if !url.starts_with("http://") && !url.starts_with("https://") {
            continue;
        }
        if !seen.insert(url.trim_end_matches('/').to_ascii_lowercase()) {
            continue;
        }
        let safe_title = escape_xml(if feed.title.trim().is_empty() {
            url
        } else {
            feed.title.trim()
        });
        out.push_str("    <outline type=\"rss\" text=\"");
        out.push_str(&safe_title);
        out.push_str("\" title=\"");
        out.push_str(&safe_title);
        out.push_str("\" xmlUrl=\"");
        out.push_str(&escape_xml(url));
        out.push('"');
        if let Some(ref html) = feed.html_url
            && (html.starts_with("http://") || html.starts_with("https://"))
        {
            out.push_str(" htmlUrl=\"");
            out.push_str(&escape_xml(html));
            out.push('"');
        }
        out.push_str(" />\n");
    }

    out.push_str("  </body>\n");
    out.push_str("</opml>\n");
    out
}

fn find_tag_end(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'>' {
                    return Some(i);
                }
            }
        }
        i += 1;
    }
    None
}

fn parse_xml_attributes(input: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        if name_start == i {
            i += 1;
            continue;
        }
        let name = input[name_start..i].to_string();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let quote = bytes[i];
        let val = if quote == b'"' || quote == b'\'' {
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            let raw = &input[val_start..i];
            if i < bytes.len() {
                i += 1;
            }
            unescape_xml(raw)
        } else {
            let val_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            unescape_xml(&input[val_start..i])
        };
        attrs.push((name, val));
    }
    attrs
}

fn get_attr_ci<'a>(attrs: &'a [(String, String)], key_lower: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key_lower))
        .map(|(_, v)| v.as_str())
}

pub fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn unescape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_opml_skips_music_and_unescapes_entities() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <opml version="2.0">
          <head><title>Subs</title></head>
          <body>
            <outline text="Tech &amp; Science">
              <outline type="rss" text="Rust &amp; Friends" xmlUrl="https://example.com/feed.xml?a=1&amp;b=2" htmlUrl="https://example.com" />
              <outline type="rss" text="Music Album" medium="music" xmlUrl="https://example.com/music.xml" />
              <outline type="rss" text="Music List" medium="musicL" xmlUrl="https://example.com/list.xml" />
            </outline>
            <outline type="rss" title="Direct &quot;Show&quot;" xmlUrl="https://example.com/feed.xml?a=1&amp;b=2" />
            <outline type="rss" title="Second Show" xmlUrl="https://second.example/rss" />
          </body>
        </opml>"#;

        let feeds = parse_opml(xml).expect("valid OPML");
        assert_eq!(feeds.len(), 2);
        assert_eq!(feeds[0].title, "Rust & Friends");
        assert_eq!(feeds[0].xml_url, "https://example.com/feed.xml?a=1&b=2");
        assert_eq!(feeds[0].category.as_deref(), Some("Tech & Science"));
        assert_eq!(feeds[1].title, "Second Show");
        assert_eq!(feeds[1].category, None);
    }

    #[test]
    fn export_and_reimport_round_trip_excludes_music() {
        let feeds = vec![
            OpmlFeed {
                title: "Show <One> & \"Two\"".into(),
                xml_url: "https://one.example/rss.xml?x=1&y=2".into(),
                html_url: Some("https://one.example".into()),
                category: None,
                medium: None,
            },
            OpmlFeed {
                title: "Album".into(),
                xml_url: "https://music.example/album.xml".into(),
                html_url: None,
                category: None,
                medium: Some("music".into()),
            },
        ];
        let xml = export_opml("My Podcasts & More", &feeds);
        assert!(xml.contains("My Podcasts &amp; More"));
        assert!(!xml.contains("music.example"));
        let reparsed = parse_opml(&xml).expect("reparse");
        assert_eq!(reparsed.len(), 1);
        assert_eq!(reparsed[0].title, "Show <One> & \"Two\"");
        assert_eq!(reparsed[0].xml_url, "https://one.example/rss.xml?x=1&y=2");
        assert_eq!(reparsed[0].html_url.as_deref(), Some("https://one.example"));
    }

    #[test]
    fn rejects_empty_or_non_opml() {
        assert!(parse_opml("").is_err());
        assert!(parse_opml("hello world").is_err());
    }
}
