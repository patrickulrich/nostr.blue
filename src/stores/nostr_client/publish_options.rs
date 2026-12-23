//! Unified Nostr publishing options, content tag enrichment, and feed promotion
//! helpers shared across all composers.
//!
//! Centralizing NIP-36 content warnings, NIP-70 protected tags, NIP-57 zap
//! splits, zapraiser targets, NIP-27 mentions, NIP-18 quotes, NIP-30 custom
//! emojis, and NIP-92 `imeta` attachment enrichment keeps every composer DRY
//! and gives media, poll, and long-form creators the same Nostr tooling as notes.

use super::notes::{extract_quote_tags, publish_note_tracked};
use super::types::{convert_raw_tags, PublishResult};
use crate::utils::custom_emoji::build_custom_emoji_tags;
use crate::utils::mention_extractor::{create_mention_tags, extract_mentioned_pubkeys};
use nostr::event::Tag;
use nostrblue_protocol::zap_splits::{build_zap_split_tags, ZapSplit};
use std::collections::HashSet;

/// Cross-cutting Nostr publishing options supported across composers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PublishOptions {
    /// NIP-36 content warning (`Some("")` = flag only, `Some(reason)` = labeled).
    pub content_warning: Option<String>,
    /// NIP-70 protected event (`["-"]`), restricting rebroadcast outside NIP-42 relays.
    pub is_protected: bool,
    /// NIP-57 zap splits as `(pubkey_hex, relative_weight)` pairs.
    pub zap_splits: Vec<(String, u64)>,
    /// Optional Zapraiser goal target in satoshis (serialized as millisatoshis).
    pub zapraiser_sats: Option<u64>,
    /// Optional explicit relay URLs (used where protocol kinds embed relay hints).
    pub target_relays: Vec<String>,
    /// When true, also enqueue a Kind 1 feed note promoting the published event.
    pub promote_to_feed: bool,
    /// Additional raw string tags (`[key, val, ...]`).
    pub extra_tags: Vec<Vec<String>>,
}

impl PublishOptions {
    /// Convert configured options into raw string tags for inspection/preview or
    /// forwarding into publishing helpers.
    pub fn to_raw_tags(&self) -> Vec<Vec<String>> {
        let mut raw = Vec::new();

        if let Some(target_sats) = self.zapraiser_sats
            && target_sats > 0
        {
            raw.push(vec![
                "zapraiser".to_string(),
                target_sats.saturating_mul(1000).to_string(),
            ]);
        }

        let configured_splits: Vec<ZapSplit> = self
            .zap_splits
            .iter()
            .filter(|(pk, w)| !pk.trim().is_empty() && *w > 0)
            .map(|(pk, w)| ZapSplit {
                pubkey_hex: pk.trim().to_string(),
                relay_hint: None,
                weight: *w,
            })
            .collect();
        for tag in build_zap_split_tags(&configured_splits) {
            raw.push(tag.to_vec());
        }

        if let Some(ref reason) = self.content_warning {
            if reason.trim().is_empty() {
                raw.push(vec!["content-warning".to_string()]);
            } else {
                raw.push(vec![
                    "content-warning".to_string(),
                    reason.trim().to_string(),
                ]);
            }
        }

        if self.is_protected {
            raw.push(vec!["-".to_string()]);
        }

        for extra in &self.extra_tags {
            if !extra.is_empty() {
                raw.push(extra.clone());
            }
        }

        raw
    }

    /// Convert configured options into typed `nostr::event::Tag`s.
    pub fn to_nostr_tags(&self) -> Vec<Tag> {
        let mut tags = Vec::new();

        if let Some(target_sats) = self.zapraiser_sats
            && target_sats > 0
        {
            tags.push(Tag::custom(
                "zapraiser",
                vec![target_sats.saturating_mul(1000).to_string()],
            ));
        }

        let configured_splits: Vec<ZapSplit> = self
            .zap_splits
            .iter()
            .filter(|(pk, w)| !pk.trim().is_empty() && *w > 0)
            .map(|(pk, w)| ZapSplit {
                pubkey_hex: pk.trim().to_string(),
                relay_hint: None,
                weight: *w,
            })
            .collect();
        for raw_tag in build_zap_split_tags(&configured_splits) {
            let parts = raw_tag.to_vec();
            if parts.len() >= 2 {
                tags.push(Tag::custom(parts[0].as_str(), parts[1..].to_vec()));
            }
        }

        if let Some(ref reason) = self.content_warning {
            let trimmed = reason.trim();
            tags.push(Tag::custom(
                "content-warning",
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                },
            ));
        }

        if self.is_protected {
            tags.push(Tag::protected());
        }

        if !self.extra_tags.is_empty() {
            tags.extend(convert_raw_tags(self.extra_tags.clone()));
        }

        tags
    }
}

/// Normalize a list of hashtags: trim whitespace, strip leading `#` signs,
/// lowercase, drop empties, and deduplicate while preserving order.
pub fn normalize_hashtags(raw: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in raw {
        let clean = item.trim().trim_start_matches('#').trim().to_lowercase();
        if !clean.is_empty() && seen.insert(clean.clone()) {
            out.push(clean);
        }
    }
    out
}

/// Extract NIP-27 `@mentions` (`p`), NIP-18 `nostr:` quotes (`q`), and
/// NIP-30 custom `:emoji:` tags from free-form caption or body text.
pub fn extract_text_enrichment_tags(content: &str) -> Vec<Tag> {
    let mut tags = Vec::new();
    let mentioned_pubkeys = extract_mentioned_pubkeys(content);
    tags.extend(create_mention_tags(&mentioned_pubkeys));
    tags.extend(extract_quote_tags(content));
    tags.extend(build_custom_emoji_tags(content));
    dedupe_p_tags(&mut tags);
    tags
}

/// Deduplicate `p` tags by pubkey content while preserving first occurrence.
pub fn dedupe_p_tags(tags: &mut Vec<Tag>) {
    let mut seen_pubkeys = HashSet::new();
    tags.retain(|tag| {
        if tag.kind() == "p"
            && let Some(pk) = tag.content()
        {
            return seen_pubkeys.insert(pk.to_string());
        }
        true
    });
}

/// Enqueue an optional Kind 1 announcement note promoting a freshly published
/// non-note event (photo, video, voice message, poll, article, etc.).
pub async fn promote_event_to_feed(
    headline: &str,
    nostr_uri_or_bech32: &str,
    hashtags: &[String],
    content_warning: Option<String>,
) -> Result<PublishResult, String> {
    let clean_ref = nostr_uri_or_bech32
        .trim()
        .strip_prefix("nostr:")
        .unwrap_or(nostr_uri_or_bech32.trim());
    if clean_ref.is_empty() {
        return Err("Missing event reference for feed promotion".to_string());
    }
    let headline = headline.trim();
    let mut body = if headline.is_empty() {
        format!("nostr:{clean_ref}")
    } else {
        format!("{headline}\n\nnostr:{clean_ref}")
    };
    let clean_tags = normalize_hashtags(hashtags.iter().cloned());
    if !clean_tags.is_empty() {
        let tag_line = clean_tags
            .iter()
            .take(5)
            .map(|t| format!("#{t}"))
            .collect::<Vec<_>>()
            .join(" ");
        body.push_str(&format!("\n\n{tag_line}"));
    }
    let raw_tags: Vec<Vec<String>> = clean_tags
        .into_iter()
        .map(|t| vec!["t".to_string(), t])
        .collect();
    publish_note_tracked(body, raw_tags, content_warning, false).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_hashtags_strips_hash_lowercases_and_dedupes() {
        let out = normalize_hashtags(vec![
            " #Nostr ".to_string(),
            "bitcoin".to_string(),
            "NOSTR".to_string(),
            "###".to_string(),
            "  ".to_string(),
            "#Photography".to_string(),
        ]);
        assert_eq!(out, vec!["nostr", "bitcoin", "photography"]);
    }

    #[test]
    fn publish_options_emits_expected_nip_tags() {
        let pk_hex = "a".repeat(64);
        let opts = PublishOptions {
            content_warning: Some("spoilers".to_string()),
            is_protected: true,
            zap_splits: vec![(pk_hex.clone(), 3)],
            zapraiser_sats: Some(21_000),
            target_relays: vec![],
            promote_to_feed: false,
            extra_tags: vec![vec!["client".to_string(), "nostr.blue".to_string()]],
        };
        let raw = opts.to_raw_tags();
        assert!(raw.contains(&vec!["zapraiser".to_string(), "21000000".to_string()]));
        assert!(raw.contains(&vec!["content-warning".to_string(), "spoilers".to_string()]));
        assert!(raw.contains(&vec!["-".to_string()]));
        assert!(raw.iter().any(|t| t.first().map(String::as_str) == Some("zap")
            && t.get(1).map(String::as_str) == Some(pk_hex.as_str())));
        assert!(raw.contains(&vec!["client".to_string(), "nostr.blue".to_string()]));

        let typed = opts.to_nostr_tags();
        assert!(typed.iter().any(|t| t.kind() == "-"));
        assert!(typed.iter().any(|t| t.kind() == "content-warning"));
        assert!(typed.iter().any(|t| t.kind() == "zapraiser"));
        assert!(typed.iter().any(|t| t.kind() == "zap"));
    }

    #[test]
    fn empty_content_warning_reason_emits_bare_tag() {
        let opts = PublishOptions {
            content_warning: Some("   ".to_string()),
            ..Default::default()
        };
        assert_eq!(opts.to_raw_tags(), vec![vec!["content-warning".to_string()]]);
    }
}
