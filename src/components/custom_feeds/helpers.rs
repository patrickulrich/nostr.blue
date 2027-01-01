//! Pure normalization, validation, list extraction, and CRUD helpers for the
//! Custom Feed Creator UI.

use crate::feeds::definition::{FeedDefinition, FeedSource, HomeContentTypes};
use crate::hooks::UserList;
use nostr::event::Kind;
use nostr::key::PublicKey;
use nostr::nips::nip19::{FromBech32, Nip19};
use nostr::types::url::RelayUrl;

/// Curated emoji icon palette for custom feeds.
pub const CUSTOM_FEED_ICONS: &[&str] = &[
    "✨", "🔥", "⚡", "🤖", "🌍", "📸", "🎬", "📰", "🎙️", "💻", "🎨", "🎵", "📚", "🏆", "🧭", "📌",
];

/// Generate a URL-safe, collision-free feed ID from `name`.
pub fn slugify_feed_id(name: &str, existing_ids: &[String], now_secs: u64) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-');
    let base = if trimmed.is_empty() {
        format!("custom-{now_secs}")
    } else {
        format!("custom-{}", &trimmed[..trimmed.len().min(32)])
    };
    if !existing_ids.iter().any(|id| id == &base) {
        return base;
    }
    for suffix in 2..10_000usize {
        let candidate = format!("{base}-{suffix}");
        if !existing_ids.iter().any(|id| id == &candidate) {
            return candidate;
        }
    }
    format!("{base}-{now_secs}")
}

/// Extract normalized hashtags (`#t` tags) from a NIP-51 Interest List / Set (`10015`/`30015`).
pub fn extract_list_hashtags(list: &UserList) -> Vec<String> {
    let mut tags = Vec::new();
    for tag in &list.tags {
        if tag.kind() == "t"
            && let Some(val) = tag.content()
            && let Some(norm) = normalize_hashtag(val)
            && !tags.contains(&norm)
        {
            tags.push(norm);
        }
    }
    tags
}

/// Extract valid relay URLs (`relay` tags) from a NIP-51 Relay Set (`30002`).
pub fn extract_list_relays(list: &UserList) -> Vec<String> {
    let mut urls = Vec::new();
    for tag in &list.tags {
        if tag.kind() == "relay"
            && let Some(val) = tag.content()
            && let Some(norm) = normalize_relay_url(val)
            && !urls.contains(&norm)
        {
            urls.push(norm);
        }
    }
    urls
}

/// Normalize a user-typed hashtag (strip leading `#`, lowercase, reject whitespace).
pub fn normalize_hashtag(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('#').trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    Some(trimmed.to_lowercase())
}

/// Normalize a user-typed relay URL (auto-prefix `wss://`, validate with `RelayUrl`).
pub fn normalize_relay_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if trimmed.starts_with("wss://") || trimmed.starts_with("ws://") {
        trimmed.to_string()
    } else {
        format!("wss://{trimmed}")
    };
    let parsed = RelayUrl::parse(&candidate).ok()?;
    Some(parsed.to_string())
}

/// Normalize a base32 geohash prefix (1–12 characters).
pub fn normalize_geohash(raw: &str) -> Option<String> {
    const GEOHASH_ALPHABET: &str = "0123456789bcdefghjkmnpqrstuvwxyz";
    let norm = raw.trim().to_lowercase();
    if norm.is_empty() || norm.len() > 12 {
        return None;
    }
    if norm.chars().all(|c| GEOHASH_ALPHABET.contains(c)) {
        Some(norm)
    } else {
        None
    }
}

/// Parse hex pubkey, `npub1…`, or `nprofile1…` into a canonical hex pubkey.
pub fn parse_author_input(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("nostr:")
        .or_else(|| trimmed.strip_prefix("NOSTR:"))
        .unwrap_or(trimmed);
    if let Ok(pk) = PublicKey::parse(stripped) {
        return Some(pk.to_hex());
    }
    if let Ok(Nip19::Profile(profile)) = Nip19::from_bech32(stripped) {
        return Some(profile.public_key.to_hex());
    }
    None
}

/// Compact chip label for a [`FeedSource`] clause inside the editor.
pub fn source_badge_label(src: &FeedSource) -> String {
    match src {
        FeedSource::Following => "Following".to_string(),
        FeedSource::Global => "Global".to_string(),
        FeedSource::PeopleList { name, identifier } => {
            let label = if !name.is_empty() { name } else { identifier };
            format!("List: {label}")
        }
        FeedSource::InterestSet {
            name,
            identifier,
            hashtags,
        } => {
            let label = if !name.is_empty() { name } else { identifier };
            if hashtags.is_empty() {
                format!("Interests: {label}")
            } else {
                format!("{label} ({} tags)", hashtags.len())
            }
        }
        FeedSource::Authors { pubkeys } => {
            if pubkeys.len() == 1 {
                format!("Author: {}", crate::utils::truncate_pubkey(&pubkeys[0]))
            } else {
                format!("{} authors", pubkeys.len())
            }
        }
        FeedSource::Hashtags { tags } => {
            let joined = tags
                .iter()
                .take(3)
                .map(|t| format!("#{t}"))
                .collect::<Vec<_>>()
                .join(" ");
            if tags.len() > 3 {
                format!("{joined} +{}", tags.len() - 3)
            } else {
                joined
            }
        }
        FeedSource::Relay { url } => url
            .trim_start_matches("wss://")
            .trim_start_matches("ws://")
            .trim_end_matches('/')
            .to_string(),
        FeedSource::RelaySet { name, urls } => {
            let label = if !name.is_empty() {
                name.as_str()
            } else {
                "Relay Set"
            };
            format!("{label} ({})", urls.len())
        }
        FeedSource::Geohash { prefixes } => {
            format!("Area: {}", prefixes.join(", "))
        }
        FeedSource::Dvm {
            pubkey,
            d_tag,
            name,
            ..
        } => {
            if let Some(label) = name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                format!("DVM: {label}")
            } else if let Some(d) = d_tag.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                format!("DVM: {d}")
            } else {
                format!("DVM: {}", crate::utils::truncate_pubkey(pubkey))
            }
        }
    }
}

/// Build a pinned-ready [`FeedDefinition`] backed by a single NIP-90 `kind:5300` DVM source.
pub fn build_dvm_feed_definition(
    pubkey_hex: String,
    d_tag: Option<String>,
    name: String,
    relays: Vec<String>,
    existing_ids: &[String],
    now_secs: u64,
) -> FeedDefinition {
    let clean_name = if name.trim().is_empty() {
        format!("DVM {}", crate::utils::truncate_pubkey(&pubkey_hex))
    } else {
        name.trim().to_string()
    };
    let id = slugify_feed_id(&clean_name, existing_ids, now_secs);
    FeedDefinition {
        id,
        name: clean_name.clone(),
        icon: "🤖".to_string(),
        sources: vec![FeedSource::Dvm {
            pubkey: pubkey_hex,
            d_tag,
            name: Some(clean_name),
            relays,
        }],
        content_types: HomeContentTypes {
            photos: true,
            articles: true,
            ..HomeContentTypes::default()
        },
        include_replies: true,
        pinned_to_home: true,
        ..Default::default()
    }
}

/// Short kind badge for live preview rows.
pub fn kind_badge_label(kind: Kind) -> &'static str {
    match kind.as_u16() {
        1 => "Note",
        6 | 16 => "Repost",
        20 => "Photo",
        21 | 34235 => "Video",
        22 | 34236 => "Short",
        1068 | 6969 => "Poll",
        1111 => "Topic",
        1222 | 1244 => "Voice",
        9802 => "Highlight",
        30023 => "Article",
        _ => "Post",
    }
}

/// Compact summary of enabled content types for manager list cards.
pub fn content_types_summary(ct: &HomeContentTypes) -> String {
    let mut parts = Vec::new();
    if ct.notes {
        parts.push("Notes");
    }
    if ct.reposts {
        parts.push("Reposts");
    }
    if ct.topic_posts {
        parts.push("Topics");
    }
    if ct.photos {
        parts.push("Photos");
    }
    if ct.videos {
        parts.push("Videos");
    }
    if ct.shorts {
        parts.push("Shorts");
    }
    if ct.voice {
        parts.push("Voice");
    }
    if ct.articles {
        parts.push("Articles");
    }
    if ct.polls {
        parts.push("Polls");
    }
    if ct.highlights {
        parts.push("Highlights");
    }
    if parts.is_empty() {
        "Notes".to_string()
    } else if parts.len() <= 4 {
        parts.join(" · ")
    } else {
        format!("{} +{} more", parts[..3].join(" · "), parts.len() - 3)
    }
}

/// Insert or replace a custom feed by `id`.
pub fn upsert_custom_feed(feeds: &mut Vec<FeedDefinition>, feed: FeedDefinition) {
    if let Some(existing) = feeds.iter_mut().find(|f| f.id == feed.id) {
        *existing = feed;
    } else {
        feeds.push(feed);
    }
}

/// Reorder a custom feed up (`delta = -1`) or down (`delta = 1`).
pub fn move_custom_feed(feeds: &mut [FeedDefinition], id: &str, delta: isize) -> bool {
    let Some(idx) = feeds.iter().position(|f| f.id == id) else {
        return false;
    };
    let target = idx as isize + delta;
    if target < 0 || (target as usize) >= feeds.len() {
        return false;
    }
    feeds.swap(idx, target as usize);
    true
}

/// Build a unique duplicate of `source` ready to save or edit.
pub fn duplicate_custom_feed(
    existing: &[FeedDefinition],
    source: &FeedDefinition,
    now_secs: u64,
) -> FeedDefinition {
    let mut copy = source.clone();
    copy.name = format!("{} (Copy)", source.name.trim());
    let ids: Vec<String> = existing.iter().map(|f| f.id.clone()).collect();
    copy.id = slugify_feed_id(&copy.name, &ids, now_secs);
    copy
}

/// Built-in starter templates to make creating a first custom feed effortless.
pub fn starter_template(kind: &str) -> FeedDefinition {
    match kind {
        "media" => FeedDefinition {
            name: "Media & Art".to_string(),
            icon: "📸".to_string(),
            sources: vec![FeedSource::Following],
            content_types: HomeContentTypes {
                notes: false,
                reposts: false,
                topic_posts: false,
                photos: true,
                videos: true,
                shorts: true,
                articles: false,
                polls: false,
                voice: false,
                highlights: false,
            },
            ..Default::default()
        },
        "reads" => FeedDefinition {
            name: "Long-Form Reads".to_string(),
            icon: "📰".to_string(),
            sources: vec![FeedSource::Following],
            content_types: HomeContentTypes {
                notes: false,
                reposts: false,
                topic_posts: false,
                photos: false,
                videos: false,
                shorts: false,
                articles: true,
                polls: false,
                voice: false,
                highlights: true,
            },
            ..Default::default()
        },
        "topic" => FeedDefinition {
            name: "Bitcoin & Nostr".to_string(),
            icon: "⚡".to_string(),
            sources: vec![FeedSource::Hashtags {
                tags: vec!["bitcoin".to_string(), "nostr".to_string()],
            }],
            content_types: HomeContentTypes::default(),
            ..Default::default()
        },
        "dvm" => FeedDefinition {
            name: "Trending DVM".to_string(),
            icon: "🤖".to_string(),
            sources: vec![FeedSource::Dvm {
                pubkey: crate::stores::dvm_store::DEFAULT_CONTENT_DVM.to_string(),
                d_tag: None,
                name: Some("Default Feed DVM".to_string()),
                relays: Vec::new(),
            }],
            content_types: HomeContentTypes {
                photos: true,
                articles: true,
                ..HomeContentTypes::default()
            },
            include_replies: true,
            ..Default::default()
        },
        _ => FeedDefinition::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_feed_id_generates_unique_clean_slugs() {
        let existing = vec!["custom-bitcoin-art".to_string()];
        assert_eq!(
            slugify_feed_id("Bitcoin & Art!", &[], 100),
            "custom-bitcoin-art"
        );
        assert_eq!(
            slugify_feed_id("Bitcoin & Art!", &existing, 100),
            "custom-bitcoin-art-2"
        );
        assert_eq!(slugify_feed_id("   ", &[], 999), "custom-999");
    }

    #[test]
    fn normalizers_validate_hashtags_relays_and_geohashes() {
        assert_eq!(normalize_hashtag(" #NostrDev "), Some("nostrdev".to_string()));
        assert_eq!(normalize_hashtag("has space"), None);
        assert_eq!(
            normalize_relay_url("relay.damus.io"),
            Some("wss://relay.damus.io".to_string())
        );
        assert_eq!(normalize_relay_url("not a relay"), None);
        assert_eq!(normalize_geohash("9q8yy"), Some("9q8yy".to_string()));
        assert_eq!(normalize_geohash("invalid!"), None);
    }

    #[test]
    fn crud_helpers_upsert_move_and_duplicate() {
        let mut feeds = vec![
            FeedDefinition {
                id: "a".to_string(),
                name: "Alpha".to_string(),
                ..Default::default()
            },
            FeedDefinition {
                id: "b".to_string(),
                name: "Beta".to_string(),
                ..Default::default()
            },
        ];
        assert!(move_custom_feed(&mut feeds, "b", -1));
        assert_eq!(feeds[0].id, "b");
        assert!(!move_custom_feed(&mut feeds, "b", -1));

        let dup = duplicate_custom_feed(&feeds, &feeds[0], 42);
        assert_eq!(dup.name, "Beta (Copy)");
        assert_ne!(dup.id, "b");

        let mut updated = feeds[0].clone();
        updated.name = "Beta Updated".to_string();
        upsert_custom_feed(&mut feeds, updated);
        assert_eq!(feeds.len(), 2);
        assert_eq!(feeds[0].name, "Beta Updated");
    }
}
