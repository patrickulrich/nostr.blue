//! Deep backend-aware local content search across `nostr-ndb` (native) and
//! `nostr-sqlite` (web WASM), enforcing the full extended query grammar.
//!
//! Backend strategies:
//! - **Native (`nostr-ndb` via `PolicyNdbDatabase`)**:
//!   - Sliding `until = min_created_at.saturating_sub(1)` pagination over
//!     `nostrdb`'s FTS index (`kind:1`, `kind:30023`) to walk cleanly past the
//!     128-result per-query limit;
//!   - `kind:30023` title/summary/tag supplement + bounded sliding scan
//!     fallback for CJK, short (`word_len < 2`), or infix queries that the
//!     ASCII word-prefix FTS tokenizer misses;
//!   - Bounded sliding scans for non-FTS-indexed kinds.
//! - **Web (`nostr-sqlite`)**:
//!   - Selective `longest_token` `INSTR` prefilter with sliding `until`
//!     pagination across the full database, plus bounded fallback for `t` /
//!     `summary` tag hits and filter-only queries.
//! - **Universal Rust matcher (both platforms)**:
//!   - Noisy kinds (reactions, reposts, zap receipts, contact lists, relay
//!     lists, file headers, gift wraps, DM envelopes) are excluded;
//!   - Only `content` and allowlisted tag values (`title`, `description`,
//!     `subject`, `name`, `t`, `summary`) participate in free-text matching;
//!   - Full support for contiguous `"exact phrases"`, word-boundary `-exclude`
//!     (`-art` keeps `artist`, drops `fine art`), `OR` groups, `to:` (`p` tags),
//!     `label:`/`L:` (NIP-32 `l`/`L` tags), `group:` (NIP-29 `h` tags),
//!     `kind:reply`, `kind:media`, and NIP-73 `i`/`k` external content scopes.

use super::content_search::ContentSearchResult;
use super::query_parser::{has_query_predicates, ParsedSearchQuery, PseudoKind};
use crate::stores::nostr_client::NOSTR_CLIENT;
use core::str::FromStr;
use dioxus::prelude::ReadableExt;
use nostr::filter::SingleLetterTag;
use nostr::nips::nip73::ExternalContentId;
use nostr_sdk::prelude::*;
use nostrblue_protocol::CompactSortExt;
use std::collections::HashSet;

/// Kinds never surfaced in local search results.
const EXCLUDED_KINDS: &[u16] = &[
    7,     // reactions
    6,     // reposts (content is just a reference)
    16,    // generic reposts
    9735,  // zap receipts
    3,     // contact lists
    10002, // relay lists
    1063,  // file metadata headers
    1064,  // file headers
    1059,  // gift wraps
    14,    // channel messages (envelopes)
];

/// Tag names whose VALUES participate in free-text matching.
const MATCHABLE_TAG_NAMES: &[&str] = &["title", "description", "subject", "name", "t", "summary"];

/// Media kinds recognized automatically by `kind:media`.
const MEDIA_EVENT_KINDS: &[u16] = &[20, 21, 22, 34235, 34236];

/// Media file extensions recognized inside content URLs / `blossom:` URIs for `kind:media`.
const MEDIA_URL_EXTENSIONS: &[&str] = &[
    ".jpg", ".jpeg", ".png", ".gif", ".webp", ".avif", ".bmp", ".svg", ".mp4", ".webm", ".mov",
    ".mkv", ".m4v", ".m3u8",
];

/// `nostrdb` returns at most 128 FTS rows per query; paginate via sliding `until`.
#[cfg(feature = "native")]
const NDB_FTS_PAGE_SIZE: usize = 128;
#[cfg(feature = "native")]
const NDB_FTS_MAX_PAGES: usize = 8;

/// Page size & page budgets for sliding-window database scans (no 400-event cap).
const SCAN_PAGE_SIZE: usize = 500;
const SCAN_MAX_PAGES: usize = 6;
const SUPPLEMENT_MAX_PAGES: usize = 3;
const MAX_OR_PUSH_ALTS: usize = 6;

fn recency_bonus(event: &Event) -> u32 {
    let now_secs = crate::platform::timestamp::now_secs();
    let age_days = now_secs.saturating_sub(event.created_at.as_secs()) / 86400;
    if age_days < 1 {
        6
    } else if age_days < 7 {
        3
    } else {
        0
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Returns `true` when `needle_lower` appears in `haystack_lower` bounded on
/// both sides by non-word characters (so `-art` matches `"fine art"` and
/// `"art!"` but does NOT match `"artist"` or `"smart"`).
pub fn contains_word_boundary(haystack_lower: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return false;
    }
    let mut search_from = 0usize;
    while let Some(rel) = haystack_lower[search_from..].find(needle_lower) {
        let start = search_from + rel;
        let end = start + needle_lower.len();
        let left_ok = haystack_lower[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_word_char(c));
        let right_ok = haystack_lower[end..]
            .chars()
            .next()
            .is_none_or(|c| !is_word_char(c));
        if left_ok && right_ok {
            return true;
        }
        if let Some(ch) = haystack_lower[start..].chars().next() {
            search_from = start + ch.len_utf8();
        } else {
            break;
        }
    }
    false
}

fn matchable_tag_values_lower(event: &Event) -> Vec<String> {
    event
        .tags
        .iter()
        .filter(|tag| MATCHABLE_TAG_NAMES.contains(&tag.kind()))
        .filter_map(|tag| tag.content().map(str::to_lowercase))
        .collect()
}

fn event_has_reply_tag(event: &Event) -> bool {
    event
        .tags
        .iter()
        .any(|tag| tag.kind() == "e" && tag.content().is_some_and(|v| !v.is_empty()))
}

fn token_looks_like_media_url(raw_token: &str) -> bool {
    let trimmed = raw_token
        .trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | ',' | ';'));
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("blossom:"))
    {
        return false;
    }
    let without_frag = lower.split('#').next().unwrap_or(&lower);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);
    MEDIA_URL_EXTENSIONS
        .iter()
        .any(|ext| without_query.ends_with(ext))
}

fn event_has_media(event: &Event) -> bool {
    if MEDIA_EVENT_KINDS.contains(&event.kind.as_u16()) {
        return true;
    }
    if event.tags.iter().any(|tag| tag.kind() == "imeta") {
        return true;
    }
    event
        .content
        .split_whitespace()
        .any(token_looks_like_media_url)
}

fn event_matches_to_mentions(event: &Event, parsed: &ParsedSearchQuery) -> bool {
    if parsed.to_pubkeys.is_empty() && parsed.to_mentions.is_empty() {
        return true;
    }
    let mut required_hexes: Vec<String> = parsed.to_pubkeys.iter().map(|pk| pk.to_hex()).collect();
    for raw in &parsed.to_mentions {
        if let Ok(pk) = PublicKey::from_hex(raw) {
            let hex = pk.to_hex();
            if !required_hexes.contains(&hex) {
                required_hexes.push(hex);
            }
        } else if let Ok(nip19) = nostr::nips::nip19::Nip19::from_bech32(raw) {
            let pk_opt = match nip19 {
                nostr::nips::nip19::Nip19::Pubkey(pk) => Some(pk),
                nostr::nips::nip19::Nip19::Profile(p) => Some(p.public_key),
                _ => None,
            };
            if let Some(pk) = pk_opt {
                let hex = pk.to_hex();
                if !required_hexes.contains(&hex) {
                    required_hexes.push(hex);
                }
            }
        }
    }
    if required_hexes.is_empty() {
        // Unresolved non-hex `to:` mention cannot match any `p` tag reliably.
        return false;
    }
    let p_tags: Vec<String> = event
        .tags
        .iter()
        .filter(|t| t.kind() == "p")
        .filter_map(|t| t.content().map(str::to_ascii_lowercase))
        .collect();
    required_hexes
        .iter()
        .all(|req| p_tags.iter().any(|p| p == req))
}

fn event_matches_labels(event: &Event, parsed: &ParsedSearchQuery) -> bool {
    for lbl in &parsed.labels {
        let matched = event.tags.iter().any(|tag| {
            tag.kind() == "l"
                && tag
                    .content()
                    .is_some_and(|v| v.eq_ignore_ascii_case(lbl.as_str()))
        });
        if !matched {
            return false;
        }
    }
    for ns in &parsed.label_namespaces {
        let matched = event.tags.iter().any(|tag| {
            let slice = tag.as_slice();
            (tag.kind() == "L"
                && slice
                    .get(1)
                    .is_some_and(|v| v.eq_ignore_ascii_case(ns.as_str())))
                || (tag.kind() == "l"
                    && slice
                        .get(2)
                        .is_some_and(|mark| mark.eq_ignore_ascii_case(ns.as_str())))
        });
        if !matched {
            return false;
        }
    }
    true
}

fn event_matches_groups(event: &Event, parsed: &ParsedSearchQuery) -> bool {
    for grp in &parsed.groups {
        let matched = event.tags.iter().any(|tag| {
            tag.kind() == "h"
                && tag
                    .content()
                    .is_some_and(|v| v.eq_ignore_ascii_case(grp.as_str()))
        });
        if !matched {
            return false;
        }
    }
    true
}

fn normalize_url_for_compare(url: &Url) -> String {
    let mut cloned = url.clone();
    cloned.set_fragment(None);
    cloned.as_str().trim_end_matches('/').to_ascii_lowercase()
}

fn external_id_matches_i_tag(expected: &ExternalContentId, raw_i_val: &str) -> bool {
    let trimmed = raw_i_val.trim();
    if trimmed.is_empty() {
        return false;
    }
    match expected {
        ExternalContentId::Url(target_url) => {
            if let Ok(mut tag_url) = Url::parse(trimmed) {
                tag_url.set_fragment(None);
                let target_host = target_url
                    .host_str()
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_default();
                let tag_host = tag_url
                    .host_str()
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_default();
                if target_url.path() == "/" && target_url.query().is_none() {
                    return !target_host.is_empty()
                        && (tag_host == target_host
                            || tag_host.ends_with(&format!(".{target_host}")));
                }
                let norm_target = normalize_url_for_compare(target_url);
                let norm_tag = normalize_url_for_compare(&tag_url);
                return norm_tag == norm_target
                    || norm_tag.starts_with(&format!("{norm_target}/"));
            }
            false
        }
        ExternalContentId::Book(target_isbn) => {
            let target_clean: String = target_isbn
                .chars()
                .filter(|c| !matches!(c, '-' | ' '))
                .collect();
            if let Ok(ExternalContentId::Book(tag_isbn)) = ExternalContentId::from_str(trimmed) {
                let tag_clean: String = tag_isbn
                    .chars()
                    .filter(|c| !matches!(c, '-' | ' '))
                    .collect();
                return tag_clean.eq_ignore_ascii_case(&target_clean);
            }
            false
        }
        ExternalContentId::Geohash(target_geo) => {
            if let Ok(ExternalContentId::Geohash(tag_geo)) = ExternalContentId::from_str(trimmed) {
                let tg = tag_geo.to_ascii_lowercase();
                let qg = target_geo.to_ascii_lowercase();
                return tg == qg || tg.starts_with(&qg);
            }
            false
        }
        other => {
            if let Ok(parsed_tag) = ExternalContentId::from_str(trimmed) {
                if parsed_tag == *other {
                    return true;
                }
                return parsed_tag
                    .to_string()
                    .eq_ignore_ascii_case(&other.to_string());
            }
            trimmed.eq_ignore_ascii_case(&other.to_string())
        }
    }
}

fn event_matches_external_ids(event: &Event, parsed: &ParsedSearchQuery) -> bool {
    if parsed.external_ids.is_empty() {
        return true;
    }
    let i_values: Vec<&str> = event
        .tags
        .iter()
        .filter(|t| t.kind() == "i")
        .filter_map(|t| t.content())
        .collect();
    let k_values: Vec<&str> = event
        .tags
        .iter()
        .filter(|t| t.kind() == "k")
        .filter_map(|t| t.content())
        .collect();

    for expected in &parsed.external_ids {
        let matched_i = i_values
            .iter()
            .any(|v| external_id_matches_i_tag(expected, v));
        if !matched_i {
            return false;
        }
        // If the event carries explicit `k` tags, ensure at least one is compatible
        // with the expected NIP-73 kind (events omitting `k` still match on `i`).
        if !k_values.is_empty() {
            let expected_k = expected.kind().to_string();
            if !k_values
                .iter()
                .any(|k| k.eq_ignore_ascii_case(&expected_k))
            {
                return false;
            }
        }
    }
    true
}

fn event_matches_pseudo_kinds(event: &Event, parsed: &ParsedSearchQuery) -> bool {
    for pk in &parsed.pseudo_kinds {
        match pk {
            PseudoKind::Reply => {
                if !event_has_reply_tag(event) {
                    return false;
                }
            }
            PseudoKind::Media => {
                if !event_has_media(event) {
                    return false;
                }
            }
        }
    }
    true
}

fn text_or_tags_contain(content_lower: &str, tag_values_lower: &[String], needle_lower: &str) -> bool {
    content_lower.contains(needle_lower)
        || tag_values_lower.iter().any(|v| v.contains(needle_lower))
}

fn text_or_tags_contain_word(
    content_lower: &str,
    tag_values_lower: &[String],
    needle_lower: &str,
) -> bool {
    contains_word_boundary(content_lower, needle_lower)
        || tag_values_lower
            .iter()
            .any(|v| contains_word_boundary(v, needle_lower))
}

/// Enforce every client-side predicate in `parsed` against `event`
/// (shared between `local_search` and `content_search::apply_client_side_filters`):
/// - Word-boundary `-exclude` terms across content & allowlisted tags
/// - Contiguous `"exact phrases"`
/// - `OR` groups (at least one alternative per group)
/// - `to:` (`p` tags), `label:`/`L:` (NIP-32), `group:` (NIP-29), `kind:reply`,
///   `kind:media`, and NIP-73 `i`/`k` external content scopes.
pub fn event_matches_query_predicates(event: &Event, parsed: &ParsedSearchQuery) -> bool {
    if !event_matches_pseudo_kinds(event, parsed) {
        return false;
    }
    if !event_matches_to_mentions(event, parsed) {
        return false;
    }
    if !event_matches_labels(event, parsed) {
        return false;
    }
    if !event_matches_groups(event, parsed) {
        return false;
    }
    if !event_matches_external_ids(event, parsed) {
        return false;
    }

    let need_text_scan = !parsed.exclude_terms.is_empty()
        || !parsed.exact_phrases.is_empty()
        || !parsed.or_groups.is_empty();
    if !need_text_scan {
        return true;
    }

    let content_lower = event.content.to_lowercase();
    let tag_values = matchable_tag_values_lower(event);

    for ex in &parsed.exclude_terms {
        let ex_lower = ex.to_lowercase();
        if text_or_tags_contain_word(&content_lower, &tag_values, &ex_lower) {
            return false;
        }
    }

    for phrase in &parsed.exact_phrases {
        let phrase_lower = phrase.to_lowercase();
        if !phrase_lower.is_empty() && !text_or_tags_contain(&content_lower, &tag_values, &phrase_lower)
        {
            return false;
        }
    }

    for group in &parsed.or_groups {
        if group.is_empty() {
            continue;
        }
        let any_hit = group.iter().any(|alt| {
            let alt_lower = alt.to_lowercase();
            !alt_lower.is_empty() && text_or_tags_contain(&content_lower, &tag_values, &alt_lower)
        });
        if !any_hit {
            return false;
        }
    }

    true
}

/// Tokenized match score for an event against lowercased `terms`.
///
/// Every term must match (in `content` or an allowlisted tag value) or the
/// event is rejected (`None`). More content hits, tag hits and recency score
/// higher.
#[cfg(test)]
pub fn score_local_match(event: &Event, terms: &[String]) -> Option<u32> {
    if terms.is_empty() {
        return None;
    }
    if EXCLUDED_KINDS.contains(&event.kind.as_u16()) {
        return None;
    }
    let content_lower = event.content.to_lowercase();
    let mut score = 0u32;
    for term in terms {
        let mut matched = false;
        if content_lower.contains(term.as_str()) {
            score += 10;
            if content_lower.starts_with(term.as_str()) {
                score += 2;
            }
            matched = true;
        }
        if !matched {
            for tag in event.tags.iter() {
                if !MATCHABLE_TAG_NAMES.contains(&tag.kind()) {
                    continue;
                }
                if let Some(value) = tag.content()
                    && value.to_lowercase().contains(term.as_str())
                {
                    score += 8;
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            return None;
        }
    }
    score += recency_bonus(event);
    Some(score)
}

/// Full local scoring and validation of `event` against `parsed` (all structural
/// filters + free terms + exact phrases + OR groups + word-boundary excludes +
/// pseudo-kinds + NIP-32/NIP-29/NIP-73 tags).
pub fn score_local_parsed_match(event: &Event, parsed: &ParsedSearchQuery) -> Option<u32> {
    if EXCLUDED_KINDS.contains(&event.kind.as_u16()) {
        return None;
    }
    if !parsed.authors.is_empty() && !parsed.authors.contains(&event.pubkey) {
        return None;
    }
    if let Some(since) = parsed.since
        && event.created_at < since
    {
        return None;
    }
    if let Some(until) = parsed.until
        && event.created_at > until
    {
        return None;
    }
    for hashtag in &parsed.hashtags {
        let has_tag = event.tags.iter().any(|t| {
            t.kind() == "t"
                && t.content()
                    .is_some_and(|v| v.eq_ignore_ascii_case(hashtag.as_str()))
        });
        if !has_tag {
            return None;
        }
    }
    if !event_matches_query_predicates(event, parsed) {
        return None;
    }

    let free_terms: Vec<String> = if !parsed.free_terms.is_empty() {
        parsed
            .free_terms
            .iter()
            .map(|t| t.to_lowercase())
            .filter(|t| !t.is_empty())
            .collect()
    } else if parsed.exact_phrases.is_empty()
        && parsed.or_groups.is_empty()
        && !parsed.text.trim().is_empty()
    {
        parsed
            .text
            .split_whitespace()
            .map(|t| t.to_lowercase())
            .filter(|t| !t.is_empty())
            .collect()
    } else {
        Vec::new()
    };

    let content_lower = event.content.to_lowercase();
    let tag_values = matchable_tag_values_lower(event);
    let mut score = 0u32;

    for term in &free_terms {
        if content_lower.contains(term.as_str()) {
            score += 10;
            if content_lower.starts_with(term.as_str()) {
                score += 2;
            }
        } else if tag_values.iter().any(|v| v.contains(term.as_str())) {
            score += 8;
        } else {
            return None;
        }
    }

    for phrase in &parsed.exact_phrases {
        let phrase_lower = phrase.to_lowercase();
        if content_lower.contains(phrase_lower.as_str()) {
            score += 16;
        } else if tag_values.iter().any(|v| v.contains(phrase_lower.as_str())) {
            score += 12;
        }
    }

    for group in &parsed.or_groups {
        let mut best_alt = 0u32;
        for alt in group {
            let alt_lower = alt.to_lowercase();
            if alt_lower.is_empty() {
                continue;
            }
            if content_lower.contains(alt_lower.as_str()) {
                best_alt = best_alt.max(10);
            } else if tag_values.iter().any(|v| v.contains(alt_lower.as_str())) {
                best_alt = best_alt.max(8);
            }
        }
        score += best_alt;
    }

    if score == 0 {
        score = 1;
    }
    score += recency_bonus(event);
    Some(score)
}

#[cfg(feature = "native")]
fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF // Hiragana / Katakana
            | 0x3400..=0x4DBF // CJK Unified Ideographs Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xAC00..=0xD7AF // Hangul Syllables
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
    )
}

#[cfg(feature = "native")]
fn is_ndb_fts_query_eligible(term: &str) -> bool {
    let trimmed = term.trim();
    if trimmed.is_empty() || trimmed.chars().any(is_cjk_char) {
        return false;
    }
    trimmed.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w.len() >= 2)
}

fn pick_longest_and_token(parsed: &ParsedSearchQuery) -> Option<String> {
    let mut best: Option<String> = None;
    let consider = |best: &mut Option<String>, cand: &str| {
        let trimmed = cand.trim();
        if trimmed.is_empty() {
            return;
        }
        if best
            .as_ref()
            .is_none_or(|cur| trimmed.chars().count() > cur.chars().count())
        {
            *best = Some(trimmed.to_string());
        }
    };
    for phrase in &parsed.exact_phrases {
        consider(&mut best, phrase);
    }
    for term in &parsed.free_terms {
        consider(&mut best, term);
    }
    if best.is_none()
        && parsed.or_groups.is_empty()
        && !parsed.text.trim().is_empty()
    {
        for word in parsed.text.split_whitespace() {
            consider(&mut best, word);
        }
    }
    best
}

fn build_structural_base_filter(parsed: &ParsedSearchQuery, kinds: &[Kind]) -> Filter {
    let mut filter = Filter::new().kinds(kinds.to_vec());
    if !parsed.hashtags.is_empty() {
        filter = filter.hashtags(parsed.hashtags.iter().map(|s| s.as_str()));
    }
    if !parsed.authors.is_empty() {
        filter = filter.authors(parsed.authors.iter().cloned());
    }
    if !parsed.to_pubkeys.is_empty() {
        filter = filter.pubkeys(parsed.to_pubkeys.iter().copied());
    }
    if !parsed.labels.is_empty() {
        filter = filter.custom_tags(SingleLetterTag::LOWERCASE_L, parsed.labels.iter().cloned());
    }
    if !parsed.label_namespaces.is_empty() {
        filter = filter.custom_tags(
            SingleLetterTag::UPPERCASE_L,
            parsed.label_namespaces.iter().cloned(),
        );
    }
    if !parsed.groups.is_empty() {
        filter = filter.custom_tags(SingleLetterTag::LOWERCASE_H, parsed.groups.iter().cloned());
    }
    let mut exact_i: Vec<String> = Vec::new();
    for ext in &parsed.external_ids {
        match ext {
            ExternalContentId::Url(url) => {
                if url.path() != "/" || url.query().is_some() {
                    let s = url.as_str().to_string();
                    let trimmed = s.trim_end_matches('/').to_string();
                    exact_i.push(s);
                    if !trimmed.is_empty() && !exact_i.contains(&trimmed) {
                        exact_i.push(trimmed);
                    }
                }
            }
            ExternalContentId::Book(_) | ExternalContentId::Geohash(_) => {
                // Book hyphens and Geohash prefixes are matched cleanly in Rust.
            }
            other => exact_i.push(other.to_string()),
        }
    }
    if !exact_i.is_empty() {
        filter = filter.custom_tags(SingleLetterTag::LOWERCASE_I, exact_i);
    }
    if let Some(since) = parsed.since {
        filter = filter.since(since);
    }
    if let Some(until) = parsed.until {
        filter = filter.until(until);
    }
    filter
}

/// Paginate a local DB query using sliding `until = min_created_at.saturating_sub(1)`,
/// scoring and deduplicating unseen events into `out`.
#[allow(clippy::too_many_arguments)]
async fn run_sliding_db_query(
    client: &Client,
    base_filter: &Filter,
    search_token: Option<&str>,
    page_size: usize,
    max_pages: usize,
    target_results: usize,
    parsed: &ParsedSearchQuery,
    contact_pubkeys: &[PublicKey],
    seen: &mut HashSet<EventId>,
    out: &mut Vec<ContentSearchResult>,
) {
    let mut cursor_until = parsed.until;
    for _ in 0..max_pages {
        if out.len() >= target_results {
            break;
        }
        let mut filter = base_filter.clone().limit(page_size);
        if let Some(tok) = search_token {
            filter = filter.search(tok);
        }
        if let Some(u) = cursor_until {
            filter = filter.until(u);
        }
        let events = match client.database().query(filter).await {
            Ok(ev) => ev,
            Err(e) => {
                log::debug!("Local search paginated DB query failed: {e}");
                break;
            }
        };
        let batch_len = events.len();
        if batch_len == 0 {
            break;
        }
        let mut min_ts = u64::MAX;
        for event in events {
            min_ts = min_ts.min(event.created_at.as_secs());
            if !seen.insert(event.id) {
                continue;
            }
            if let Some(score) = score_local_parsed_match(&event, parsed) {
                let is_from_contact = contact_pubkeys.contains(&event.pubkey);
                out.push(ContentSearchResult {
                    is_from_contact,
                    relevance: score + if is_from_contact { 10_000 } else { 0 },
                    server_rank: None,
                    source_is_wot: false,
                    event,
                    engagement: None,
                });
            }
        }
        if batch_len < page_size || min_ts == 0 || min_ts == u64::MAX {
            break;
        }
        let next_until = min_ts.saturating_sub(1);
        if let Some(since) = parsed.since
            && next_until < since.as_secs()
        {
            break;
        }
        cursor_until = Some(Timestamp::from(next_until));
    }
}

/// Search the local SDK database for events matching the parsed query,
/// restricted to `kinds`. Returns scored results (highest first), up to
/// `limit`.
pub async fn search_local_content(
    parsed: &ParsedSearchQuery,
    kinds: &[Kind],
    limit: usize,
    contact_pubkeys: &[PublicKey],
) -> Vec<ContentSearchResult> {
    if !has_query_predicates(parsed) {
        return Vec::new();
    }

    let client = match NOSTR_CLIENT.peek().clone() {
        Some(c) => c,
        None => return Vec::new(),
    };

    let effective_kinds: Vec<Kind> = if !parsed.kinds.is_empty() {
        parsed.kinds.clone()
    } else if parsed.pseudo_kinds.contains(&PseudoKind::Media) && kinds == [Kind::TextNote] {
        vec![
            Kind::TextNote,
            Kind::Custom(20),
            Kind::Custom(21),
            Kind::Custom(22),
        ]
    } else {
        kinds.to_vec()
    };

    let target_results = limit.saturating_mul(2).max(limit);
    let mut seen: HashSet<EventId> = HashSet::new();
    let mut results: Vec<ContentSearchResult> = Vec::new();

    #[cfg(feature = "native")]
    {
        let fts_kinds: Vec<Kind> = effective_kinds
            .iter()
            .copied()
            .filter(|k| *k == Kind::TextNote || *k == Kind::LongFormTextNote)
            .collect();
        let non_fts_kinds: Vec<Kind> = effective_kinds
            .iter()
            .copied()
            .filter(|k| *k != Kind::TextNote && *k != Kind::LongFormTextNote)
            .collect();

        if !fts_kinds.is_empty() {
            let fts_base = build_structural_base_filter(parsed, &fts_kinds);
            let primary_token = pick_longest_and_token(parsed);
            let mut ran_fts = false;

            if let Some(ref tok) = primary_token
                && is_ndb_fts_query_eligible(tok)
            {
                ran_fts = true;
                run_sliding_db_query(
                    &client,
                    &fts_base,
                    Some(tok.as_str()),
                    NDB_FTS_PAGE_SIZE,
                    NDB_FTS_MAX_PAGES,
                    target_results,
                    parsed,
                    contact_pubkeys,
                    &mut seen,
                    &mut results,
                )
                .await;
            } else if primary_token.is_none() && !parsed.or_groups.is_empty() {
                let first_group = &parsed.or_groups[0];
                if first_group
                    .iter()
                    .take(MAX_OR_PUSH_ALTS)
                    .all(|alt| is_ndb_fts_query_eligible(alt))
                {
                    ran_fts = true;
                    for alt in first_group.iter().take(MAX_OR_PUSH_ALTS) {
                        run_sliding_db_query(
                            &client,
                            &fts_base,
                            Some(alt.as_str()),
                            NDB_FTS_PAGE_SIZE,
                            NDB_FTS_MAX_PAGES,
                            target_results,
                            parsed,
                            contact_pubkeys,
                            &mut seen,
                            &mut results,
                        )
                        .await;
                    }
                }
            }

            // `nostrdb` FTS indexes body `content`, not `title`/`summary`/`t` tags on
            // `kind:30023` articles — run a bounded supplement when articles are in scope.
            if fts_kinds.contains(&Kind::LongFormTextNote) && results.len() < target_results {
                let article_base =
                    build_structural_base_filter(parsed, &[Kind::LongFormTextNote]);
                run_sliding_db_query(
                    &client,
                    &article_base,
                    None,
                    SCAN_PAGE_SIZE,
                    SUPPLEMENT_MAX_PAGES,
                    target_results,
                    parsed,
                    contact_pubkeys,
                    &mut seen,
                    &mut results,
                )
                .await;
            }

            // Bounded sliding scan fallback for CJK, `word_len < 2`, infix terms,
            // filter-only queries, or when FTS returned fewer hits than `limit`.
            if !ran_fts || results.len() < limit {
                run_sliding_db_query(
                    &client,
                    &fts_base,
                    None,
                    SCAN_PAGE_SIZE,
                    SCAN_MAX_PAGES,
                    target_results,
                    parsed,
                    contact_pubkeys,
                    &mut seen,
                    &mut results,
                )
                .await;
            }
        }

        if !non_fts_kinds.is_empty() && results.len() < target_results {
            let non_fts_base = build_structural_base_filter(parsed, &non_fts_kinds);
            run_sliding_db_query(
                &client,
                &non_fts_base,
                None,
                SCAN_PAGE_SIZE,
                SCAN_MAX_PAGES,
                target_results,
                parsed,
                contact_pubkeys,
                &mut seen,
                &mut results,
            )
            .await;
        }
    }

    #[cfg(not(feature = "native"))]
    {
        let base_filter = build_structural_base_filter(parsed, &effective_kinds);
        let primary_token = pick_longest_and_token(parsed);
        let mut ran_prefilter = false;

        if let Some(ref tok) = primary_token {
            ran_prefilter = true;
            run_sliding_db_query(
                &client,
                &base_filter,
                Some(tok.as_str()),
                SCAN_PAGE_SIZE,
                SCAN_MAX_PAGES,
                target_results,
                parsed,
                contact_pubkeys,
                &mut seen,
                &mut results,
            )
            .await;
        } else if !parsed.or_groups.is_empty() {
            ran_prefilter = true;
            for alt in parsed.or_groups[0].iter().take(MAX_OR_PUSH_ALTS) {
                run_sliding_db_query(
                    &client,
                    &base_filter,
                    Some(alt.as_str()),
                    SCAN_PAGE_SIZE,
                    SCAN_MAX_PAGES,
                    target_results,
                    parsed,
                    contact_pubkeys,
                    &mut seen,
                    &mut results,
                )
                .await;
            }
        }

        // Supplement / filter-only scan (covers `t`/`summary` tag matches outside
        // `nostr-sqlite`'s `INSTR` column set and queries without text tokens).
        if !ran_prefilter || results.len() < limit {
            run_sliding_db_query(
                &client,
                &base_filter,
                None,
                SCAN_PAGE_SIZE,
                SUPPLEMENT_MAX_PAGES,
                target_results,
                parsed,
                contact_pubkeys,
                &mut seen,
                &mut results,
            )
            .await;
        }
    }

    results.sort_compact_by_key(|r| std::cmp::Reverse(r.relevance));
    results.truncate(limit);
    log::debug!(
        "Local search for '{}' returned {} results",
        parsed.raw,
        results.len()
    );
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::search::query_parser::parse_query;

    fn event_with(kind: Kind, content: &str, tags: Vec<Vec<&str>>) -> Event {
        let keys = Keys::generate();
        let built_tags: Vec<Tag> = tags
            .into_iter()
            .filter_map(|row| Tag::parse(row).ok())
            .collect();
        EventBuilder::new(kind, content)
            .tags(built_tags)
            .finalize(&keys)
            .unwrap()
    }

    fn terms(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn all_terms_must_match() {
        let ev = event_with(Kind::TextNote, "hello world", vec![]);
        assert!(score_local_match(&ev, &terms(&["hello"])).is_some());
        assert!(score_local_match(&ev, &terms(&["hello", "world"])).is_some());
        assert!(score_local_match(&ev, &terms(&["hello", "missing"])).is_none());
    }

    #[test]
    fn matching_is_case_insensitive() {
        let ev = event_with(Kind::TextNote, "Hello WORLD", vec![]);
        assert!(score_local_match(&ev, &terms(&["hello", "world"])).is_some());
    }

    #[test]
    fn noisy_kinds_are_excluded() {
        let reaction = event_with(Kind::Reaction, "hello", vec![]);
        assert!(score_local_match(&reaction, &terms(&["hello"])).is_none());
        let repost = event_with(Kind::Repost, "hello", vec![]);
        assert!(score_local_match(&repost, &terms(&["hello"])).is_none());
    }

    #[test]
    fn allowlisted_tag_values_match() {
        let article = event_with(
            Kind::LongFormTextNote,
            "completely different body text",
            vec![vec!["title", "Bitcoin Scaling"]],
        );
        assert!(score_local_match(&article, &terms(&["bitcoin"])).is_some());
    }

    #[test]
    fn non_allowlisted_tag_values_never_match() {
        // client/alt/p/e/a tag values must not produce hits
        let note = event_with(
            Kind::TextNote,
            "nothing relevant here",
            vec![
                vec!["client", "brandnewapp"],
                vec!["alt", "hidden description"],
            ],
        );
        assert!(score_local_match(&note, &terms(&["brandnewapp"])).is_none());
        assert!(score_local_match(&note, &terms(&["hidden"])).is_none());
    }

    #[test]
    fn empty_terms_never_match() {
        let ev = event_with(Kind::TextNote, "hello", vec![]);
        assert!(score_local_match(&ev, &[]).is_none());
    }

    #[test]
    fn word_boundary_exclude_keeps_artist_and_drops_fine_art() {
        let q = parse_query("gallery -art");
        let artist_note = event_with(Kind::TextNote, "Local artist opens a new gallery", vec![]);
        let fine_art_note = event_with(Kind::TextNote, "Fine art gallery opening tonight!", vec![]);
        let punctuated = event_with(Kind::TextNote, "Gallery for art! come visit", vec![]);

        assert!(
            score_local_parsed_match(&artist_note, &q).is_some(),
            "-art must NOT exclude 'artist'"
        );
        assert!(
            score_local_parsed_match(&fine_art_note, &q).is_none(),
            "-art MUST exclude 'fine art'"
        );
        assert!(
            score_local_parsed_match(&punctuated, &q).is_none(),
            "-art MUST exclude 'art!'"
        );
    }

    #[test]
    fn exact_phrase_and_or_groups_enforced() {
        let q_phrase = parse_query("\"lightning network\"");
        let contiguous = event_with(Kind::TextNote, "Running a Lightning Network node", vec![]);
        let split = event_with(Kind::TextNote, "Lightning fast mesh network", vec![]);
        assert!(score_local_parsed_match(&contiguous, &q_phrase).is_some());
        assert!(score_local_parsed_match(&split, &q_phrase).is_none());

        let q_or = parse_query("bitcoin OR cashu wallet");
        let hit_btc = event_with(Kind::TextNote, "My new bitcoin wallet", vec![]);
        let hit_cashu = event_with(Kind::TextNote, "Using a cashu wallet today", vec![]);
        let miss_and = event_with(Kind::TextNote, "Talking about bitcoin only", vec![]);
        let miss_or = event_with(Kind::TextNote, "A leather wallet", vec![]);
        assert!(score_local_parsed_match(&hit_btc, &q_or).is_some());
        assert!(score_local_parsed_match(&hit_cashu, &q_or).is_some());
        assert!(score_local_parsed_match(&miss_and, &q_or).is_none());
        assert!(score_local_parsed_match(&miss_or, &q_or).is_none());
    }

    #[test]
    fn to_label_group_reply_media_and_nip73_matching() {
        let target_keys = Keys::generate();
        let target_hex = target_keys.public_key().to_hex();
        let target_npub = target_keys.public_key().to_bech32().unwrap();

        // to: matches p tag
        let q_to = parse_query(&format!("to:{target_npub}"));
        let with_p = event_with(Kind::TextNote, "hello there", vec![vec!["p", &target_hex]]);
        let without_p = event_with(Kind::TextNote, "hello there", vec![]);
        assert!(score_local_parsed_match(&with_p, &q_to).is_some());
        assert!(score_local_parsed_match(&without_p, &q_to).is_none());

        // label: and L: match NIP-32 l/L tags
        let q_lbl = parse_query("label:rust L:programming");
        let with_lbl = event_with(
            Kind::TextNote,
            "Systems language",
            vec![vec!["L", "programming"], vec!["l", "rust", "programming"]],
        );
        let wrong_lbl = event_with(Kind::TextNote, "Systems language", vec![vec!["l", "go"]]);
        assert!(score_local_parsed_match(&with_lbl, &q_lbl).is_some());
        assert!(score_local_parsed_match(&wrong_lbl, &q_lbl).is_none());

        // group: matches NIP-29 h tag
        let q_grp = parse_query("group:nostr-devs");
        let in_grp = event_with(Kind::TextNote, "Standup update", vec![vec!["h", "nostr-devs"]]);
        let other_grp = event_with(Kind::TextNote, "Standup update", vec![vec!["h", "other"]]);
        assert!(score_local_parsed_match(&in_grp, &q_grp).is_some());
        assert!(score_local_parsed_match(&other_grp, &q_grp).is_none());

        // kind:reply matches e tag
        let q_reply = parse_query("kind:reply");
        let reply = event_with(
            Kind::TextNote,
            "Great point!",
            vec![vec![
                "e",
                "0000000000000000000000000000000000000000000000000000000000000001",
            ]],
        );
        let root_note = event_with(Kind::TextNote, "Standalone thought", vec![]);
        assert!(score_local_parsed_match(&reply, &q_reply).is_some());
        assert!(score_local_parsed_match(&root_note, &q_reply).is_none());

        // kind:media matches imeta tag or image/video URL
        let q_media = parse_query("kind:media");
        let with_imeta = event_with(
            Kind::TextNote,
            "Check this out",
            vec![vec!["imeta", "url https://cdn.example/pic.jpg"]],
        );
        let with_url = event_with(
            Kind::TextNote,
            "Look https://cdn.example/clip.mp4?v=1",
            vec![],
        );
        let text_only = event_with(Kind::TextNote, "Just plain words", vec![]);
        assert!(score_local_parsed_match(&with_imeta, &q_media).is_some());
        assert!(score_local_parsed_match(&with_url, &q_media).is_some());
        assert!(score_local_parsed_match(&text_only, &q_media).is_none());

        // NIP-73 site:, isbn:, doi:, geo:, podcast:guid:
        let q_site = parse_query("site:example.com");
        let web_hit = event_with(
            Kind::TextNote,
            "Great essay",
            vec![
                vec!["i", "https://blog.example.com/2026/nostr"],
                vec!["k", "web"],
            ],
        );
        let web_miss = event_with(
            Kind::TextNote,
            "Great essay",
            vec![vec!["i", "https://other.org/post"], vec!["k", "web"]],
        );
        assert!(score_local_parsed_match(&web_hit, &q_site).is_some());
        assert!(score_local_parsed_match(&web_miss, &q_site).is_none());

        let q_isbn = parse_query("isbn:978-0-7653-8203-0");
        let book_hit = event_with(
            Kind::TextNote,
            "Book review",
            vec![vec!["i", "isbn:9780765382030"], vec!["k", "isbn"]],
        );
        assert!(score_local_parsed_match(&book_hit, &q_isbn).is_some());

        let q_geo = parse_query("geo:u4pru");
        let geo_hit = event_with(
            Kind::TextNote,
            "Sunny day",
            vec![vec!["i", "geo:u4pruydqqvj"], vec!["k", "geo"]],
        );
        assert!(score_local_parsed_match(&geo_hit, &q_geo).is_some());
    }
}
