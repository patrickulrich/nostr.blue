//! Rewrite relative cross-spec links and spec wikilinks in rendered spec HTML.
//!
//! Spec docs (NIPs/NBIPs/NUTs/BUDs/NKBIPs/DIPs/Market) carry cross-references in
//! several upstream conventions:
//! - Relative `.md` links: `[NIP-13](13.md)`, `./02.md`, `./01.md#endpoints`,
//!   `/77.md#initial-message-client-to-relay`, `92.md#profile-metadata`,
//!   `legacy/11.md`, or non-spec repo docs like `error_codes.md`, `tests/12-tests.md`.
//! - Explicit-prefix `.md` links: `nip_29.md`, `nbip_01.md`, `nut_05.md`.
//! - NKBIP/AsciiDoc spec wikilinks: `[[NIP-54]]`, `[[NKBIP-04]]`, `[[NBIP-01]]`,
//!   either as raw text (Markdown) or pre-rendered `<a href="/wiki/nip-54">` (AsciiDoc).
//!
//! Resolution rules:
//! - Links to specs we **support** → in-app `/nips/<route_id>` (with
//!   `#user-content-<frag>` if a fragment was present, matching `ammonia`'s
//!   `id_prefix("user-content-")`) opened same-tab.
//! - Links to unsupported NKBIPs (`05`, `07`) → in-app `/<naddr>` live event
//!   route (same-tab).
//! - Links to other unsupported specs or non-spec repo `.md` docs → canonical
//!   upstream GitHub URL (preserving `#<frag>`) opened in a new tab.

use std::sync::LazyLock;
use regex::Regex;

use super::registry::{self, SpecType};

/// Matches an opening `<a ...>` tag, capturing its full attribute list.
static ANCHOR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)<a\b(?P<attrs>[^>]*)>"#).expect("anchor regex"));

/// Extracts an `href="..."` value from within an anchor's attribute list.
static HREF_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)\bhref="(?P<href>[^"]+)""#).expect("href regex"));

/// Matches HTML tags so we can skip rewriting literal `[[SPEC-XX]]` inside
/// `<code>`, `<pre>`, and `<a>` elements.
static HTML_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)<(?P<close>/?)(?P<name>[a-z][a-z0-9]*)\b[^>]*>"#).expect("html tag regex"));

/// Matches raw spec wikilinks like `[[NIP-54]]`, `[[NKBIP-04]]`, `[[NBIP-01]]`,
/// `[[NUT-10]]`, `[[BUD-01]]`, `[[DIP-03]]`.
static SPEC_WIKILINK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\[\[(?P<family>nkbip|nbip|nip|nut|bud|dip)-(?P<num>[0-9a-z]{1,4})\]\]")
        .expect("spec wikilink regex")
});

/// Rewrite spec cross-links and spec wikilinks in already-rendered, sanitized HTML.
///
/// `source` is the spec family of the document the HTML came from, used to
/// disambiguate bare-number references (`13.md` → NIP-13 vs NUT-13).
pub fn rewrite_spec_link_html(html: &str, source: SpecType) -> String {
    // Pass 1: rewrite `<a href="...">` targets (relative `.md`, `./`, `/XX.md`,
    // non-spec repo `.md`, and AsciiDoc-rendered `/wiki/nip-54` spec wikilinks).
    let anchored = ANCHOR_RE
        .replace_all(html, |caps: &regex::Captures| {
            let attrs = caps.name("attrs").map(|m| m.as_str()).unwrap_or("");
            let Some(hcaps) = HREF_RE.captures(attrs) else {
                return caps[0].to_string();
            };
            let href = &hcaps["href"];
            let Some((new_href, external)) = resolve_spec_href(href, source) else {
                return caps[0].to_string();
            };
            let replaced = format!("href=\"{new_href}\"");
            let mut new_attrs = attrs.replacen(&hcaps[0], &replaced, 1);
            if external && !new_attrs.contains("target=") {
                new_attrs.push_str(" target=\"_blank\"");
            }
            format!("<a{}>", new_attrs)
        })
        .into_owned();

    // Pass 2: rewrite literal `[[NIP-54]]` / `[[NKBIP-04]]` / `[[NBIP-01]]` text
    // outside `<code>`, `<pre>`, and `<a>` tags.
    rewrite_spec_wikilinks_outside_code(&anchored)
}

/// Rewrite literal `[[SPEC-XX]]` occurrences in HTML text segments, skipping
/// inside `<code>`, `<pre>`, and `<a>` elements.
fn rewrite_spec_wikilinks_outside_code(html: &str) -> String {
    if !html.contains("[[") {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len());
    let mut last = 0usize;
    let mut code_depth = 0usize;
    let mut pre_depth = 0usize;
    let mut anchor_depth = 0usize;

    for m in HTML_TAG_RE.find_iter(html) {
        let text_slice = &html[last..m.start()];
        if code_depth == 0 && pre_depth == 0 && anchor_depth == 0 && text_slice.contains("[[") {
            out.push_str(&replace_wikilinks_in_text(text_slice));
        } else {
            out.push_str(text_slice);
        }
        out.push_str(m.as_str());
        if let Some(caps) = HTML_TAG_RE.captures(m.as_str()) {
            let is_close = caps.name("close").map(|c| c.as_str() == "/").unwrap_or(false);
            let name = caps.name("name").map(|n| n.as_str()).unwrap_or("");
            if name.eq_ignore_ascii_case("code") {
                if is_close {
                    code_depth = code_depth.saturating_sub(1);
                } else {
                    code_depth += 1;
                }
            } else if name.eq_ignore_ascii_case("pre") {
                if is_close {
                    pre_depth = pre_depth.saturating_sub(1);
                } else {
                    pre_depth += 1;
                }
            } else if name.eq_ignore_ascii_case("a") {
                if is_close {
                    anchor_depth = anchor_depth.saturating_sub(1);
                } else {
                    anchor_depth += 1;
                }
            }
        }
        last = m.end();
    }

    let tail = &html[last..];
    if code_depth == 0 && pre_depth == 0 && anchor_depth == 0 && tail.contains("[[") {
        out.push_str(&replace_wikilinks_in_text(tail));
    } else {
        out.push_str(tail);
    }
    out
}

fn replace_wikilinks_in_text(text: &str) -> String {
    SPEC_WIKILINK_RE
        .replace_all(text, |caps: &regex::Captures| {
            let family = &caps["family"];
            let num = &caps["num"];
            if !is_spec_number(num) {
                return caps[0].to_string();
            }
            let Some(spec_type) = SpecType::from_prefix(&family.to_ascii_lowercase()) else {
                return caps[0].to_string();
            };
            let (href, external) = resolve_spec_target(spec_type, num, None);
            let label = format!("{}-{}", spec_type.label(), num.to_ascii_uppercase());
            if external {
                format!(
                    "<a href=\"{href}\" target=\"_blank\" rel=\"noopener noreferrer\">{label}</a>"
                )
            } else {
                format!("<a href=\"{href}\">{label}</a>")
            }
        })
        .into_owned()
}

/// Resolve a relative spec-file href (or AsciiDoc-rendered `/wiki/<spec>` href)
/// to `(new_href, is_external)`.
fn resolve_spec_href(href: &str, source: SpecType) -> Option<(String, bool)> {
    if href.contains("://") || href.starts_with('#') || href.starts_with("mailto:") {
        return None;
    }

    // Separate optional `#fragment` and `?query`.
    let (without_frag, fragment) = match href.split_once('#') {
        Some((before, frag)) if !frag.is_empty() => (before, Some(frag)),
        Some((before, _)) => (before, None),
        None => (href, None),
    };
    let path_only = without_frag.split('?').next().unwrap_or(without_frag);

    // Handle AsciiDoc-rendered spec wikilinks: `/wiki/nip-54`, `/wiki/nkbip-07`, etc.
    if let Some(slug) = path_only.strip_prefix("/wiki/") {
        if let Some((prefix, num)) = slug.split_once('-')
            && is_spec_number(num)
            && let Some(spec_type) = SpecType::from_prefix(&prefix.to_ascii_lowercase())
        {
            return Some(resolve_spec_target(spec_type, num, fragment));
        }
        return None;
    }

    // Leave in-app routes untouched (e.g. `/nips/nip-01`, `/publications/...`).
    // Root-relative `.md` paths like `/01.md` or `/77.md#anchor` fall through.
    if path_only.starts_with('/') && !path_only.ends_with(".md") {
        return None;
    }

    // Normalize leading `./` or `/` (handles `./02.md`, `./01.md#endpoints`, `/77.md#...`).
    let mut clean = path_only.trim_start_matches('/');
    while let Some(rest) = clean.strip_prefix("./") {
        clean = rest;
    }
    if !clean.ends_with(".md") {
        return None;
    }

    // 1. Check for a spec file reference (including `legacy/11.md` inside NUTs).
    if let Some((spec_type, number)) = parse_spec_file(clean, source) {
        return Some(resolve_spec_target(spec_type, &number, fragment));
    }

    // 2. Non-spec relative `.md` repo doc (e.g. `error_codes.md`, `suppl/21.md`,
    //    `tests/12-tests.md`, `legacy/README.md`) -> rewrite to upstream GitHub.
    let base = registry::repo_base_url_for(source)?;
    let mut url = format!("{base}{clean}");
    if let Some(frag) = fragment {
        url.push('#');
        url.push_str(frag);
    }
    Some((url, true))
}

/// Resolve a `(spec_type, number, optional fragment)` pair to `(href, is_external)`.
fn resolve_spec_target(
    spec_type: SpecType,
    number: &str,
    fragment: Option<&str>,
) -> (String, bool) {
    let route_id = format!("{}-{}", spec_type.prefix(), number);
    match registry::find(&route_id) {
        Some(spec) => {
            let mut url = if spec.naddr.is_some() {
                format!("/{}", spec.route_id())
            } else {
                format!("/nips/{}", spec.route_id())
            };
            if let Some(frag) = fragment {
                url.push('#');
                if !frag.starts_with("user-content-") {
                    url.push_str("user-content-");
                }
                url.push_str(frag);
            }
            (url, false)
        }
        None => {
            let mut url = registry::upstream_url_for(spec_type, number);
            let external = !url.starts_with('/');
            if let Some(frag) = fragment {
                url.push('#');
                if !external && !frag.starts_with("user-content-") {
                    url.push_str("user-content-");
                }
                url.push_str(frag);
            }
            (url, external)
        }
    }
}

/// Parse a normalized `.md` relative path into `(spec family, number)`.
///
/// Explicit prefixes (`nip_29.md`, `nbip_01.md`, `nut_05.md`, …) resolve to their
/// own family. Bare numbers (`13.md`) inherit the source document's family.
/// Inside `SpecType::Nut`, `legacy/{11,12,14}.md` also resolves to `SpecType::Nut`.
fn parse_spec_file(clean_path: &str, source: SpecType) -> Option<(SpecType, String)> {
    let stem = clean_path.trim_end_matches(".md");

    // Cashu v3 NUTs link to `legacy/11.md`, `legacy/12.md`, `legacy/14.md`.
    if source == SpecType::Nut
        && let Some(legacy_num) = stem.strip_prefix("legacy/")
        && matches!(legacy_num, "11" | "12" | "14")
    {
        return Some((SpecType::Nut, legacy_num.to_string()));
    }

    // Paths with subdirectories (e.g. `suppl/21.md`, `tests/12-tests.md`) are
    // repo docs rather than spec numbers.
    if stem.contains('/') {
        return None;
    }

    for (prefix, spec_type) in [
        ("nkbip_", SpecType::Nkbip),
        ("nbip_", SpecType::Nbip),
        ("nip_", SpecType::Nip),
        ("nut_", SpecType::Nut),
        ("bud_", SpecType::Bud),
        ("dip_", SpecType::Dip),
    ] {
        if let Some(num) = stem.strip_prefix(prefix)
            && is_spec_number(num)
        {
            return Some((spec_type, num.to_string()));
        }
    }

    // Bare number -> source family.
    if is_spec_number(stem) {
        return Some((source, stem.to_string()));
    }
    None
}

/// A spec number is 1–4 hex digits (covers `01`, `13`, `101e`, `5A`, `C7`, `F4`).
/// Restricting to hex avoids misclassifying incidental links like `readme.md`.
fn is_spec_number(s: &str) -> bool {
    (1..=4).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_nip_bare_link_goes_to_github_with_uppercase_hex() {
        let html = r#"<p>see <a href="35.md" rel="noopener noreferrer">NIP-35</a> and <a href="c7.md">NIP-C7</a></p>"#;
        let out = rewrite_spec_link_html(html, SpecType::Nip);
        assert!(out.contains("href=\"https://github.com/nostr-protocol/nips/blob/master/35.md\""));
        assert!(out.contains("href=\"https://github.com/nostr-protocol/nips/blob/master/C7.md\""));
        assert!(out.contains("target=\"_blank\""));
        assert!(out.contains("rel=\"noopener noreferrer\""));
    }

    #[test]
    fn supported_nip_bare_link_goes_in_app() {
        let html = r#"<a href="29.md" rel="noopener noreferrer">NIP-29</a>"#;
        let out = rewrite_spec_link_html(html, SpecType::Nip);
        assert!(out.contains("href=\"/nips/nip-29\""));
        assert!(!out.contains("target=\"_blank\""));
    }

    #[test]
    fn dot_slash_and_root_relative_and_fragments_work() {
        let bud_html = r##"<a href="./02.md">BUD-02</a> <a href="./01.md#endpoints">Endpoints</a>"##;
        let bud_out = rewrite_spec_link_html(bud_html, SpecType::Bud);
        assert!(bud_out.contains("href=\"/nips/bud-02\""));
        assert!(bud_out.contains("href=\"/nips/bud-01#user-content-endpoints\""));
        assert!(!bud_out.contains("target=\"_blank\""));

        let nip_html = r##"<a href="/77.md#initial-message-client-to-relay">NIP-77</a> <a href="92.md#profile-metadata">NIP-92</a> <a href="/35.md#torrents">NIP-35</a>"##;
        let nip_out = rewrite_spec_link_html(nip_html, SpecType::Nip);
        assert!(nip_out.contains("href=\"/nips/nip-77#user-content-initial-message-client-to-relay\""));
        assert!(nip_out.contains("href=\"/nips/nip-92#user-content-profile-metadata\""));
        assert!(nip_out.contains("href=\"https://github.com/nostr-protocol/nips/blob/master/35.md#torrents\""));
    }

    #[test]
    fn bare_number_inherits_source_family() {
        let html = r#"<a href="26.md">NUT-26</a>"#;
        let out = rewrite_spec_link_html(html, SpecType::Nut);
        assert!(out.contains("href=\"/nips/nut-26\""));
        let out2 = rewrite_spec_link_html(html, SpecType::Nip);
        assert!(out2.contains("nips/blob/master/26.md"));
    }

    #[test]
    fn explicit_prefix_and_nbip_links_resolve_across_families() {
        let html = r#"<a href="nut_05.md">NUT-05</a> <a href="nbip_01.md">NBIP-01</a>"#;
        let out = rewrite_spec_link_html(html, SpecType::Nip);
        assert!(out.contains("href=\"/nips/nut-05\""));
        assert!(out.contains("href=\"/nips/nbip-01\""));
    }

    #[test]
    fn non_spec_repo_md_links_go_to_upstream_github() {
        let nut_html = r#"<a href="error_codes.md">Errors</a> <a href="tests/12-tests.md">Tests</a> <a href="suppl/21.md">Suppl</a> <a href="legacy/11.md">P2PK</a>"#;
        let out = rewrite_spec_link_html(nut_html, SpecType::Nut);
        assert!(out.contains("href=\"https://github.com/cashubtc/nuts/blob/main/error_codes.md\""));
        assert!(out.contains("href=\"https://github.com/cashubtc/nuts/blob/main/tests/12-tests.md\""));
        assert!(out.contains("href=\"https://github.com/cashubtc/nuts/blob/main/suppl/21.md\""));
        assert!(out.contains("href=\"/nips/nut-11\""));
    }

    #[test]
    fn wikilinks_in_text_and_asciidoc_wiki_anchors_resolve() {
        // Markdown literal wikilinks + code exclusion
        let md = r#"<p>See [[NIP-54]], [[NKBIP-07]], [[NBIP-01]], and <code>[[NIP-01]]</code>.</p>"#;
        let out = rewrite_spec_link_html(md, SpecType::Nkbip);
        assert!(out.contains(r#"<a href="/nips/nip-54">NIP-54</a>"#));
        let nkbip07 = registry::find_nkbip_catalog("07").unwrap();
        assert!(out.contains(&format!(r#"<a href="/{}">NKBIP-07</a>"#, nkbip07.naddr)));
        assert!(out.contains(r#"<a href="/nips/nbip-01">NBIP-01</a>"#));
        assert!(out.contains("<code>[[NIP-01]]</code>"));

        // AsciiDoc pre-rendered `/wiki/nip-54` anchor
        let adoc = r#"<p>Based on <a href="/wiki/nip-54" class="wiki-link">NIP-54</a> and <a href="/wiki/bitcoin" class="wiki-link">Bitcoin</a></p>"#;
        let adoc_out = rewrite_spec_link_html(adoc, SpecType::Nkbip);
        assert!(adoc_out.contains(r#"href="/nips/nip-54""#));
        assert!(adoc_out.contains(r#"href="/wiki/bitcoin""#));
    }

    #[test]
    fn absolute_and_fragment_and_non_md_links_untouched() {
        let html = concat!(
            r#"<a href="https://example.com">x</a>"#,
            r#"<a href="/nips/nip-01">x</a>"#,
            r##"<a href="#serialization">x</a>"##,
            r#"<a href="image.png">x</a>"#,
        );
        let out = rewrite_spec_link_html(html, SpecType::Nip);
        assert_eq!(out, html);
    }

    #[test]
    fn anchors_without_href_and_other_tags_untouched() {
        let html = r#"<a name="foo"></a><abbr title="x">y</abbr>"#;
        let out = rewrite_spec_link_html(html, SpecType::Nip);
        assert_eq!(out, html);
    }
}
