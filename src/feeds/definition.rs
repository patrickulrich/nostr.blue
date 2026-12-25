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
///
/// Defaults to the classic clean Nostr experience: Kind 1 notes, NIP-18
/// reposts (Kind 6 / 16), and NIP-73 topic roots (Kind 1111). Non-note
/// verticals are opt-in toggles persisted via encrypted NIP-78 `UserPrefsBlob`.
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
    /// True when the selection matches the default clean note+repost+topic feed.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// True when at least one non-note vertical (media/long-form/structured) is enabled.
    pub fn has_extra_content(&self) -> bool {
        self.photos
            || self.videos
            || self.shorts
            || self.articles
            || self.polls
            || self.voice
            || self.highlights
    }

    /// Ensure at least one content type stays enabled so a feed never builds
    /// an empty kind list.
    pub fn ensure_non_empty(&mut self) {
        if !self.notes
            && !self.reposts
            && !self.topic_posts
            && !self.has_extra_content()
        {
            self.notes = true;
        }
    }

    /// Volume-separated kind legs so bursty kind-1 streams never crowd out
    /// low-volume long-form articles, polls, or media inside a single `limit`.
    ///
    /// - Leg 1 (Notes & Social): Kind 1, Kind 6, Kind 16 (when generic media/non-notes enabled or reposts), Kind 1111
    /// - Leg 2 (Media): Kind 20 (photos), Kind 21/34235 (videos), Kind 22/34236 (shorts), Kind 1222/1244 (voice)
    /// - Leg 3 (Long-form & Structured): Kind 30023 (articles), Kind 1068/6969 (polls), Kind 9802 (highlights)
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
            leg3.push(Kind::Custom(crate::utils::nips::zap_poll::KIND_ZAP_POLL));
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

    /// Flat list of all selected event kinds (used for realtime subscriptions
    /// and local DB queries).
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

    /// Count of enabled non-default content types (for compact header badge).
    pub fn extra_count(&self) -> usize {
        usize::from(self.photos)
            + usize::from(self.videos)
            + usize::from(self.shorts)
            + usize::from(self.articles)
            + usize::from(self.polls)
            + usize::from(self.voice)
            + usize::from(self.highlights)
    }

    /// Compact deterministic bitmask fingerprint for cache-key versioning.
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
    /// Authors from the signed-in user's Kind-3 follow list.
    Following,
    /// Global firehose across connected READ relays.
    Global,
    /// Members of one of the user's NIP-51 Kind-30000 People Lists.
    PeopleList {
        identifier: String,
        #[serde(default)]
        name: String,
    },
    /// Hashtags from a NIP-51 Kind-30015 Interest Set or Kind-10015 Interest List.
    InterestSet {
        identifier: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        hashtags: Vec<String>,
    },
    /// Specific author pubkeys (hex or npub).
    Authors { pubkeys: Vec<String> },
    /// Specific hashtags (without leading `#`).
    Hashtags { tags: Vec<String> },
    /// A single explicit relay URL.
    Relay { url: String },
    /// Multiple explicit relay URLs (e.g. from a NIP-51 Kind-30002 Relay Set).
    RelaySet {
        #[serde(default)]
        name: String,
        urls: Vec<String>,
    },
    /// NIP-52 / `#g` geohash prefixes.
    Geohash { prefixes: Vec<String> },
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
    /// Deterministic compact fingerprint of every query/filter/sort field on
    /// this definition so edits immediately invalidate stale cached feed indices.
    pub fn cache_fingerprint(&self) -> String {
        // Stable FNV-1a 64-bit hash over canonical JSON of the definition fields
        // that affect feed contents (excluding display name/icon/pin).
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

    /// True when this custom feed pulls from an open/broadcast pool (Global,
    /// Hashtags, Geohash, or explicit Relay/RelaySet without being strictly
    /// scoped to chosen authors).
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
            )
        });
        let has_author_scope = self.sources.iter().any(|s| {
            matches!(
                s,
                FeedSource::Following | FeedSource::PeopleList { .. } | FeedSource::Authors { .. }
            )
        });
        has_open && !has_author_scope
            || self
                .sources
                .iter()
                .any(|s| matches!(s, FeedSource::Global | FeedSource::Relay { .. } | FeedSource::RelaySet { .. }))
    }

    /// Whether an optimistic newly published post by `viewer_pubkey_hex` belongs
    /// in this custom feed (prevents own notes leaking into unrelated topic,
    /// author, or relay custom feeds).
    pub fn accepts_own_optimistic_post(
        &self,
        event: &nostr::event::Event,
        viewer_pubkey_hex: &str,
    ) -> bool {
        let rules = crate::feeds::classify::DynamicFeedRules::from_definition(self);
        if crate::feeds::classify::classify_event_dynamic(event, &rules).is_none() {
            return false;
        }
        if self.sources.is_empty() {
            return true;
        }
        let mut has_author_pool = false;
        let mut matches_author_pool = false;
        let mut has_global_or_tag_pool = false;
        for src in &self.sources {
            match src {
                FeedSource::Following => {
                    has_author_pool = true;
                    matches_author_pool = true;
                }
                FeedSource::Authors { pubkeys } => {
                    has_author_pool = true;
                    if pubkeys
                        .iter()
                        .any(|pk| pk.eq_ignore_ascii_case(viewer_pubkey_hex))
                    {
                        matches_author_pool = true;
                    }
                }
                FeedSource::PeopleList { .. } => {
                    has_author_pool = true;
                }
                FeedSource::Global
                | FeedSource::Hashtags { .. }
                | FeedSource::InterestSet { .. }
                | FeedSource::Geohash { .. } => {
                    has_global_or_tag_pool = true;
                }
                FeedSource::Relay { .. } | FeedSource::RelaySet { .. } => {
                    // Explicit relay feeds should wait for actual relay echo unless
                    // combined with Following/Global.
                }
            }
        }
        if !has_global_or_tag_pool && !matches_author_pool {
            return false;
        }
        let geohashes = self.geohash_prefixes();
        if !geohashes.is_empty() {
            let has_geo = event.tags.iter().any(|t| {
                let s = t.as_slice();
                s.first().map(String::as_str) == Some("g")
                    && s.get(1)
                        .is_some_and(|v| geohashes.iter().any(|g| v.eq_ignore_ascii_case(g)))
            });
            if !has_geo {
                return false;
            }
        }
        !(has_author_pool && !matches_author_pool && !has_global_or_tag_pool)
    }

    /// Short human-readable summary of sources for display in switchers/cards.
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
            })
            .collect();
        parts.join(" · ")
    }

    /// Normalized lowercase hashtags across `Hashtags` and `InterestSet` sources.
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

    /// Explicit relay URLs declared by `Relay` / `RelaySet` sources.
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

    /// Geohash prefixes declared by `Geohash` sources.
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

    /// Whether this feed displays replies (and therefore should show compact
    /// `"Replying to @name"` context headers).
    pub fn shows_reply_context(&self) -> bool {
        self.include_replies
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
}
