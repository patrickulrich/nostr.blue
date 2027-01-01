//! Declarative feed definitions, Home content-type preferences, and
//! volume-separated kind legs for both Home and Custom Feeds.

use nostr::event::Kind;
use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

fn default_custom_feed_icon() -> String {
    "✨".to_string()
}

/// Content types included in Home feeds (or a custom feed).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct HomeContentTypes {
    #[serde(default = "default_true")]
    pub notes: bool,
    #[serde(default = "default_true")]
    pub reposts: bool,
    #[serde(default = "default_true")]
    pub topic_posts: bool,
    #[serde(default)]
    pub photos: bool,
    #[serde(default)]
    pub videos: bool,
    #[serde(default)]
    pub shorts: bool,
    #[serde(default)]
    pub articles: bool,
    #[serde(default)]
    pub polls: bool,
    #[serde(default)]
    pub voice: bool,
    #[serde(default)]
    pub highlights: bool,
}

impl Default for HomeContentTypes {
    fn default() -> Self {
        Self {
            notes: true,
            reposts: true,
            topic_posts: true,
            photos: false,
            videos: false,
            shorts: false,
            articles: false,
            polls: false,
            voice: false,
            highlights: false,
        }
    }
}

impl HomeContentTypes {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn has_extra_content(&self) -> bool {
        self.photos
            || self.videos
            || self.shorts
            || self.articles
            || self.polls
            || self.voice
            || self.highlights
    }

    pub fn ensure_non_empty(&mut self) {
        if !self.notes
            && !self.reposts
            && !self.topic_posts
            && !self.has_extra_content()
        {
            self.notes = true;
        }
    }

    pub fn kind_legs(&self) -> Vec<Vec<Kind>> {
        let mut legs = Vec::with_capacity(3);

        let mut leg1 = Vec::new();
        if self.notes {
            leg1.push(Kind::TextNote);
        }
        if self.reposts {
            leg1.push(Kind::Repost);
            if self.has_extra_content() {
                leg1.push(Kind::GenericRepost);
            }
        }
        if self.topic_posts {
            leg1.push(Kind::Comment);
        }
        if !leg1.is_empty() {
            legs.push(leg1);
        }

        let mut leg2 = Vec::new();
        if self.photos {
            leg2.push(Kind::Custom(20));
        }
        if self.videos {
            leg2.push(Kind::Custom(21));
            leg2.push(Kind::Custom(34235));
        }
        if self.shorts {
            leg2.push(Kind::Custom(22));
            leg2.push(Kind::Custom(34236));
        }
        if self.voice {
            leg2.push(Kind::VoiceMessage);
            leg2.push(Kind::VoiceMessageReply);
        }
        if !leg2.is_empty() {
            legs.push(leg2);
        }

        let mut leg3 = Vec::new();
        if self.articles {
            leg3.push(Kind::LongFormTextNote);
        }
        if self.polls {
            leg3.push(Kind::Poll);
            leg3.push(Kind::Custom(nostrblue_protocol::zap_poll::KIND_ZAP_POLL));
        }
        if self.highlights {
            leg3.push(Kind::Custom(9802));
        }
        if !leg3.is_empty() {
            legs.push(leg3);
        }

        if legs.is_empty() {
            legs.push(vec![Kind::TextNote, Kind::Repost, Kind::Comment]);
        }
        legs
    }

    pub fn all_kinds(&self) -> Vec<Kind> {
        let mut kinds = Vec::new();
        for leg in self.kind_legs() {
            for k in leg {
                if !kinds.contains(&k) {
                    kinds.push(k);
                }
            }
        }
        kinds
    }

    pub fn extra_count(&self) -> usize {
        usize::from(self.photos)
            + usize::from(self.videos)
            + usize::from(self.shorts)
            + usize::from(self.articles)
            + usize::from(self.polls)
            + usize::from(self.voice)
            + usize::from(self.highlights)
    }

    pub fn cache_fingerprint(&self) -> String {
        let mut bits = 0u16;
        if self.notes { bits |= 1 << 0; }
        if self.reposts { bits |= 1 << 1; }
        if self.topic_posts { bits |= 1 << 2; }
        if self.photos { bits |= 1 << 3; }
        if self.videos { bits |= 1 << 4; }
        if self.shorts { bits |= 1 << 5; }
        if self.articles { bits |= 1 << 6; }
        if self.polls { bits |= 1 << 7; }
        if self.voice { bits |= 1 << 8; }
        if self.highlights { bits |= 1 << 9; }
        format!("ct{bits:03x}")
    }
}

/// Source clause inside a composable custom feed.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FeedSource {
    Following,
    Global,
    PeopleList {
        identifier: String,
        #[serde(default)]
        name: String,
    },
    InterestSet {
        identifier: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        hashtags: Vec<String>,
    },
    Authors { pubkeys: Vec<String> },
    Hashtags { tags: Vec<String> },
    Relay { url: String },
    RelaySet {
        #[serde(default)]
        name: String,
        urls: Vec<String>,
    },
    Geohash { prefixes: Vec<String> },
    Dvm {
        pubkey: String,
        #[serde(default)]
        d_tag: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        relays: Vec<String>,
    },
}

/// Ordering strategy for a custom feed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedSortOrder {
    #[default]
    Chronological,
    Engagement,
}

/// User-authored custom feed saved inside encrypted `UserPrefsBlob` (`AppSettings.home_feed`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct FeedDefinition {
    pub id: String,
    pub name: String,
    #[serde(default = "default_custom_feed_icon")]
    pub icon: String,
    #[serde(default)]
    pub sources: Vec<FeedSource>,
    #[serde(default)]
    pub content_types: HomeContentTypes,
    #[serde(default)]
    pub include_replies: bool,
    #[serde(default)]
    pub excluded_authors: Vec<String>,
    #[serde(default)]
    pub excluded_keywords: Vec<String>,
    #[serde(default)]
    pub wot_only: bool,
    #[serde(default)]
    pub sort_order: FeedSortOrder,
    #[serde(default = "default_true")]
    pub pinned_to_home: bool,
}

impl Default for FeedDefinition {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            icon: default_custom_feed_icon(),
            sources: vec![FeedSource::Following],
            content_types: HomeContentTypes::default(),
            include_replies: false,
            excluded_authors: Vec::new(),
            excluded_keywords: Vec::new(),
            wot_only: false,
            sort_order: FeedSortOrder::Chronological,
            pinned_to_home: true,
        }
    }
}

impl FeedDefinition {
    pub fn cache_fingerprint(&self) -> String {
        let mut h: u64 = 0xcbf29ce484222325;
        let feed_byte = |h: &mut u64, b: u8| {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x100000001b3);
        };
        let feed_str = |h: &mut u64, s: &str| {
            for b in s.as_bytes() {
                feed_byte(h, *b);
            }
            feed_byte(h, 0xff);
        };
        feed_str(&mut h, &self.content_types.cache_fingerprint());
        feed_byte(&mut h, u8::from(self.include_replies));
        feed_byte(&mut h, u8::from(self.wot_only));
        feed_byte(
            &mut h,
            match self.sort_order {
                FeedSortOrder::Chronological => 0,
                FeedSortOrder::Engagement => 1,
            },
        );
        if let Ok(sources_json) = serde_json::to_string(&self.sources) {
            feed_str(&mut h, &sources_json);
        }
        for a in &self.excluded_authors {
            feed_str(&mut h, a);
        }
        feed_byte(&mut h, 0xfe);
        for kw in &self.excluded_keywords {
            feed_str(&mut h, kw);
        }
        format!("def{h:016x}")
    }

    pub fn is_open_broadcast(&self) -> bool {
        if self.sources.is_empty() {
            return true;
        }
        let has_open = self.sources.iter().any(|s| {
            matches!(
                s,
                FeedSource::Global
                    | FeedSource::Hashtags { .. }
                    | FeedSource::InterestSet { .. }
                    | FeedSource::Geohash { .. }
                    | FeedSource::Relay { .. }
                    | FeedSource::RelaySet { .. }
                    | FeedSource::Dvm { .. }
            )
        });
        let has_author_scope = self.sources.iter().any(|s| {
            matches!(
                s,
                FeedSource::Following | FeedSource::PeopleList { .. } | FeedSource::Authors { .. }
            )
        });
        has_open && !has_author_scope
            || self.sources.iter().any(|s| {
                matches!(
                    s,
                    FeedSource::Global
                        | FeedSource::Relay { .. }
                        | FeedSource::RelaySet { .. }
                        | FeedSource::Dvm { .. }
                )
            })
    }

    pub fn source_summary(&self) -> String {
        if self.sources.is_empty() {
            return "Global".to_string();
        }
        let parts: Vec<String> = self
            .sources
            .iter()
            .map(|src| match src {
                FeedSource::Following => "Following".to_string(),
                FeedSource::Global => "Global".to_string(),
                FeedSource::PeopleList { name, identifier } => {
                    if !name.is_empty() {
                        format!("List: {name}")
                    } else {
                        format!("List: {identifier}")
                    }
                }
                FeedSource::InterestSet {
                    name,
                    identifier,
                    hashtags,
                } => {
                    if !name.is_empty() {
                        format!("Interests: {name}")
                    } else if !identifier.is_empty() {
                        format!("Interests: {identifier}")
                    } else {
                        format!("{} tags", hashtags.len())
                    }
                }
                FeedSource::Authors { pubkeys } => {
                    format!(
                        "{} {}",
                        pubkeys.len(),
                        if pubkeys.len() == 1 {
                            "author"
                        } else {
                            "authors"
                        }
                    )
                }
                FeedSource::Hashtags { tags } => tags
                    .iter()
                    .take(3)
                    .map(|t| format!("#{}", t.trim_start_matches('#')))
                    .collect::<Vec<_>>()
                    .join(" "),
                FeedSource::Relay { url } => url
                    .trim_start_matches("wss://")
                    .trim_start_matches("ws://")
                    .trim_end_matches('/')
                    .to_string(),
                FeedSource::RelaySet { name, urls } => {
                    if !name.is_empty() {
                        format!("{name} ({} relays)", urls.len())
                    } else {
                        format!("{} relays", urls.len())
                    }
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
                        format!(
                            "DVM: {}",
                            nostrblue_protocol::format::truncate_mid(pubkey, 6, 4, "…")
                        )
                    }
                }
            })
            .collect();
        parts.join(" · ")
    }

    pub fn collected_hashtags(&self) -> Vec<String> {
        let mut tags = Vec::new();
        for src in &self.sources {
            match src {
                FeedSource::Hashtags { tags: raw } => {
                    for t in raw {
                        let norm = t.trim().trim_start_matches('#').to_lowercase();
                        if !norm.is_empty() && !tags.contains(&norm) {
                            tags.push(norm);
                        }
                    }
                }
                FeedSource::InterestSet { hashtags, .. } => {
                    for t in hashtags {
                        let norm = t.trim().trim_start_matches('#').to_lowercase();
                        if !norm.is_empty() && !tags.contains(&norm) {
                            tags.push(norm);
                        }
                    }
                }
                _ => {}
            }
        }
        tags
    }

    pub fn explicit_relay_urls(&self) -> Vec<String> {
        let mut urls = Vec::new();
        for src in &self.sources {
            match src {
                FeedSource::Relay { url } => {
                    let trimmed = url.trim().to_string();
                    if !trimmed.is_empty() && !urls.contains(&trimmed) {
                        urls.push(trimmed);
                    }
                }
                FeedSource::RelaySet { urls: set, .. } => {
                    for u in set {
                        let trimmed = u.trim().to_string();
                        if !trimmed.is_empty() && !urls.contains(&trimmed) {
                            urls.push(trimmed);
                        }
                    }
                }
                _ => {}
            }
        }
        urls
    }

    pub fn geohash_prefixes(&self) -> Vec<String> {
        let mut prefixes = Vec::new();
        for src in &self.sources {
            if let FeedSource::Geohash { prefixes: raw } = src {
                for p in raw {
                    let norm = p.trim().to_lowercase();
                    if !norm.is_empty() && !prefixes.contains(&norm) {
                        prefixes.push(norm);
                    }
                }
            }
        }
        prefixes
    }

    pub fn shows_reply_context(&self) -> bool {
        self.include_replies
    }

    pub fn has_dvm_source(&self) -> bool {
        self.sources
            .iter()
            .any(|s| matches!(s, FeedSource::Dvm { .. }))
    }

    pub fn is_dvm_only(&self) -> bool {
        !self.sources.is_empty()
            && self
                .sources
                .iter()
                .all(|s| matches!(s, FeedSource::Dvm { .. }))
    }
}

/// Home feed customization & custom feeds stored inside `AppSettings.home_feed`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HomeFeedSettings {
    #[serde(default)]
    pub content_types: HomeContentTypes,
    #[serde(default)]
    pub custom_feeds: Vec<FeedDefinition>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_home_content_types_stay_clean_notes_and_reposts() {
        let defaults = HomeContentTypes::default();
        assert!(defaults.is_default());
        assert!(!defaults.has_extra_content());
        assert_eq!(defaults.extra_count(), 0);
        let legs = defaults.kind_legs();
        assert_eq!(legs.len(), 1);
        assert_eq!(legs[0], vec![Kind::TextNote, Kind::Repost, Kind::Comment]);
    }

    #[test]
    fn volume_separated_kind_legs_split_notes_media_and_longform() {
        let types = HomeContentTypes {
            photos: true,
            articles: true,
            polls: true,
            ..HomeContentTypes::default()
        };
        assert!(types.has_extra_content());
        assert_eq!(types.extra_count(), 3);
        let legs = types.kind_legs();
        assert_eq!(legs.len(), 3);
        assert!(legs[0].contains(&Kind::TextNote));
        assert!(legs[0].contains(&Kind::Repost));
        assert!(legs[0].contains(&Kind::GenericRepost));
        assert_eq!(legs[1], vec![Kind::Custom(20)]);
        assert!(legs[2].contains(&Kind::LongFormTextNote));
        assert!(legs[2].contains(&Kind::Poll));
    }

    #[test]
    fn feed_definition_roundtrips_json_cleanly() {
        let def = FeedDefinition {
            id: "rust-devs".to_string(),
            name: "Rust & Nostr".to_string(),
            icon: "🦀".to_string(),
            sources: vec![
                FeedSource::Following,
                FeedSource::Hashtags {
                    tags: vec!["#Rust".to_string(), "nostr".to_string()],
                },
            ],
            content_types: HomeContentTypes {
                articles: true,
                ..HomeContentTypes::default()
            },
            include_replies: true,
            excluded_authors: Vec::new(),
            excluded_keywords: vec!["spam".to_string()],
            wot_only: true,
            sort_order: FeedSortOrder::Engagement,
            pinned_to_home: true,
        };
        let json = serde_json::to_string(&def).expect("serialize");
        let parsed: FeedDefinition = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, def);
        assert_eq!(parsed.collected_hashtags(), vec!["rust", "nostr"]);
    }

    #[test]
    fn feed_source_dvm_serde_roundtrip_and_minimal_defaults() {
        let full = FeedSource::Dvm {
            pubkey: "0d9ec486275b70f0c4faec277fc4c63b9f14cb1ca1ec029f7d76210e957e5257".to_string(),
            d_tag: Some("trending".to_string()),
            name: Some("Trending Global".to_string()),
            relays: vec!["wss://relay.damus.io".to_string()],
        };
        let json = serde_json::to_string(&full).expect("serialize full dvm");
        assert!(json.contains("\"type\":\"dvm\""));
        let parsed: FeedSource = serde_json::from_str(&json).expect("deserialize full dvm");
        assert_eq!(parsed, full);

        // Minimal JSON omitting optional fields must deserialize cleanly.
        let minimal_json = r#"{"type":"dvm","pubkey":"0d9ec486275b70f0c4faec277fc4c63b9f14cb1ca1ec029f7d76210e957e5257"}"#;
        let minimal: FeedSource =
            serde_json::from_str(minimal_json).expect("deserialize minimal dvm");
        assert_eq!(
            minimal,
            FeedSource::Dvm {
                pubkey: "0d9ec486275b70f0c4faec277fc4c63b9f14cb1ca1ec029f7d76210e957e5257"
                    .to_string(),
                d_tag: None,
                name: None,
                relays: Vec::new(),
            }
        );

        let def = FeedDefinition {
            id: "dvm-trending".to_string(),
            name: "Trending DVM".to_string(),
            sources: vec![full],
            ..FeedDefinition::default()
        };
        assert!(def.has_dvm_source());
        assert!(def.is_dvm_only());
        assert!(def.is_open_broadcast());
        assert_eq!(def.source_summary(), "DVM: Trending Global");
    }
}
