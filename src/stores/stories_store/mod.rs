//! Stories state: the last 24 hours of story-labeled media events,
//! grouped by creator. See public/docs/stories.md.
//!
//! The store keeps every parsed story it has seen ([`STORIES`]); expiry is
//! enforced where it matters — expired stories are dropped at render time
//! and swept on the next refresh — because relays may keep NIP-40 events
//! longer than the client does.
//!
//! Watched stories ([`seen`]) are device-local: nothing about who
//! watched what leaves the device unless view receipts are enabled
//! ([`receipts`]), which is off by default.

use nostrblue_protocol::CompactSortExt;
pub mod loader;
pub mod receipts;
pub mod seen;

use crate::utils::event::{imeta_fields, parse_dimensions};
use crate::utils::stories as wire;
use dioxus::prelude::*;
use nostr::event::Event;
use std::sync::LazyLock;
use regex::Regex;
use crate::platform::timestamp::now_secs;

/// One media file of a story (from its `imeta` tag, or a bare `url` tag, or
/// the first media URL in the content — in that order).
#[derive(Clone, Debug, PartialEq)]
pub struct StoryMedia {
    pub url: String,
    /// Optional validated public `imeta` `fallback` URLs for retry on load failure/timeout.
    pub fallbacks: Vec<String>,
    pub mime: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Poster/thumbnail image for videos.
    pub preview: Option<String>,
    pub is_video: bool,
    pub blurhash: Option<String>,
    pub thumbhash: Option<String>,
    pub sha256: Option<String>,
    pub plain_sha256: Option<String>,
    /// Present for E2E-encrypted Close Friends stories.
    pub encryption: Option<nostrblue_protocol::close_friends::MediaEncryption>,
    pub preview_encryption: Option<nostrblue_protocol::close_friends::MediaEncryption>,
    pub preview_sha256: Option<String>,
    pub preview_plain_sha256: Option<String>,
}

impl StoryMedia {
    pub fn aspect(&self) -> Option<f64> {
        match (self.width, self.height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => Some(f64::from(w) / f64::from(h)),
            _ => None,
        }
    }

    fn looks_like_video(url: &str, mime: Option<&str>) -> bool {
        if let Some(m) = mime {
            return m.starts_with("video/");
        }
        static VIDEO_EXT: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)\.(mp4|mov|webm|m4v|mkv)([?#]|$)").unwrap());
        VIDEO_EXT.is_match(url)
    }

    /// The reader's video rule: the event kind first (a kind 22 is a video
    /// whatever its URL looks like — Blossom URLs carry no extension), else
    /// the MIME type, else the URL extension.
    fn is_video(kind: u16, url: &str, mime: Option<&str>) -> bool {
        kind == wire::KIND_SHORT_VIDEO || Self::looks_like_video(url, mime)
    }
}

/// A single story, parsed from a kind 20/22 event or unwrapped Close Friends rumor.
#[derive(Clone, Debug, PartialEq)]
pub struct StoryPost {
    pub id: String,
    pub author: String,
    pub created_at: u64,
    pub media: StoryMedia,
    pub caption: String,
    pub overlays: Vec<wire::StoryText>,
    pub expires_at: Option<u64>,
    /// NIP-36: `None` = no tag, `Some(None)` = tag without a reason,
    /// `Some(Some(r))` = tag with reason `r`.
    pub content_warning: Option<Option<String>>,
    /// True when delivered via NIP-59 gift wrap for Close Friends.
    pub is_private: bool,
    /// Recipient pubkeys (`p` tags) on private Close Friends stories.
    pub recipients: Vec<String>,
}

impl StoryPost {
    pub fn is_expired(&self, now: u64) -> bool {
        matches!(self.expires_at, Some(exp) if exp <= now)
            || self.created_at.saturating_add(wire::STORY_WINDOW_SECS) <= now
    }

    /// Extracts the story of a public signed event, when it is one that has not expired.
    pub fn parse(event: &Event) -> Option<Self> {
        if !wire::is_story_event(event) {
            return None;
        }
        // Fail-closed: never treat a Close Friends-tagged event as a public story.
        if nostrblue_protocol::close_friends::has_close_friends_audience(&event.tags) {
            return None;
        }
        let now = now_secs();
        // Reader rule: a story older than 24 hours is gone even if a relay
        // still stores it (NIP-40 expiry is only advisory on the relay).
        if event.created_at.as_secs().saturating_add(wire::STORY_WINDOW_SECS) <= now {
            return None;
        }
        let media = parse_media(event)?;
        // Reader rule: media loads over https from a public host only.
        if !crate::utils::validation::is_public_media_url(&media.url) {
            return None;
        }
        let expires_at = event
            .tags
            .iter()
            .find(|t| t.kind() == "expiration")
            .and_then(|t| t.content())
            .and_then(|v| v.parse::<u64>().ok());
        let post = Self {
            id: event.id.to_hex(),
            author: event.pubkey.to_hex(),
            created_at: event.created_at.as_secs(),
            media,
            caption: event.content.clone(),
            overlays: wire::overlays(event),
            expires_at,
            content_warning: crate::utils::nips::nip36::get_content_warning(&event.tags),
            is_private: false,
            recipients: Vec::new(),
        };
        if post.is_expired(now) {
            return None;
        }
        Some(post)
    }

    /// Convert an unwrapped Close Friends story rumor into a renderable [`StoryPost`].
    pub fn from_private_rumor(r: &crate::stores::close_friends_store::PrivateStoryRumor) -> Self {
        Self {
            id: r.id.clone(),
            author: r.author.clone(),
            created_at: r.created_at,
            media: StoryMedia {
                url: r.media.url.clone(),
                fallbacks: r.media.fallbacks.clone(),
                mime: Some(r.media.mime.clone()),
                width: r.media.dim.map(|(w, _)| w),
                height: r.media.dim.map(|(_, h)| h),
                preview: if r.is_video {
                    r.media.preview_url.clone()
                } else {
                    None
                },
                is_video: r.is_video,
                blurhash: r.media.blurhash.clone(),
                thumbhash: r.media.thumbhash.clone(),
                sha256: r.media.ciphertext_sha256.clone(),
                plain_sha256: r.media.plaintext_sha256.clone(),
                encryption: Some(r.media.encryption.clone()),
                preview_encryption: r.media.preview_encryption.clone(),
                preview_sha256: r.media.preview_ciphertext_sha256.clone(),
                preview_plain_sha256: r.media.preview_plaintext_sha256.clone(),
            },
            caption: r.caption.clone(),
            overlays: r.overlays.clone(),
            expires_at: Some(r.expires_at),
            content_warning: r.content_warning.clone(),
            is_private: true,
            recipients: r.recipients.clone(),
        }
    }
}

/// The media of a media event: the first usable `imeta`, else the first
/// `url` tag, else the first media URL in the content.
fn parse_media(event: &Event) -> Option<StoryMedia> {
    let kind = event.kind.as_u16();
    if let Some(media) = event
        .tags
        .iter()
        .filter(|t| t.kind() == "imeta")
        .find_map(|tag| parse_imeta(tag, kind))
    {
        return Some(media);
    }
    if let Some(url) = event
        .tags
        .iter()
        .find(|t| t.kind() == "url")
        .and_then(|t| t.content())
        .filter(|u| u.starts_with("http"))
    {
        return Some(StoryMedia {
            url: url.to_string(),
            fallbacks: Vec::new(),
            mime: None,
            width: None,
            height: None,
            preview: None,
            is_video: StoryMedia::is_video(kind, url, None),
            blurhash: None,
            thumbhash: None,
            sha256: None,
            plain_sha256: None,
            encryption: None,
            preview_encryption: None,
            preview_sha256: None,
            preview_plain_sha256: None,
        });
    }
    static CONTENT_URL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)https?://\S+\.(jpe?g|png|gif|webp|avif|mp4|mov|webm)").unwrap()
    });
    CONTENT_URL.find(&event.content).map(|m| StoryMedia {
        url: m.as_str().to_string(),
        fallbacks: Vec::new(),
        mime: None,
        width: None,
        height: None,
        preview: None,
        is_video: StoryMedia::is_video(kind, m.as_str(), None),
        blurhash: None,
        thumbhash: None,
        sha256: None,
        plain_sha256: None,
        encryption: None,
        preview_encryption: None,
        preview_sha256: None,
        preview_plain_sha256: None,
    })
}

/// Key/value fields of one `imeta` tag (NIP-92), reduced to what a story
/// renders. Returns `None` when the tag has no usable `url`.
fn parse_imeta(tag: &nostr::event::Tag, kind: u16) -> Option<StoryMedia> {
    let mut url = None;
    let mut fallbacks: Vec<String> = Vec::new();
    let mut mime = None;
    let mut width = None;
    let mut height = None;
    let mut preview = None;
    let mut blurhash = None;
    let mut thumbhash = None;
    let mut sha256 = None;
    let mut plain_sha256 = None;
    for (key, value) in imeta_fields(tag) {
        let value = value.trim();
        match key {
            "url" => {
                if !value.is_empty() {
                    url = Some(value.to_string());
                }
            }
            "fallback"
                if crate::utils::validation::is_public_media_url(value)
                    && !fallbacks.iter().any(|existing| existing == value) =>
            {
                fallbacks.push(value.to_string());
            }
            "m" => mime = Some(value.to_string()),
            "dim" => {
                if let Some((w, h)) = parse_dimensions(value) {
                    width = u32::try_from(w).ok();
                    height = u32::try_from(h).ok();
                }
            }
            "image" | "thumb"
                if preview.is_none()
                    && crate::utils::validation::is_public_media_url(value) =>
            {
                preview = Some(value.to_string());
            }
            "blurhash" if !value.is_empty() => blurhash = Some(value.to_string()),
            "thumbhash" if !value.is_empty() => thumbhash = Some(value.to_string()),
            "x" if !value.is_empty() => sha256 = Some(value.to_ascii_lowercase()),
            "ox" if !value.is_empty() => plain_sha256 = Some(value.to_ascii_lowercase()),
            _ => {}
        }
    }
    let url = url.filter(|u| u.starts_with("http"))?;
    fallbacks.retain(|fb| fb != &url);
    let is_video = StoryMedia::is_video(kind, &url, mime.as_deref());
    // A photo's poster is meaningless; a video without one is still fine.
    let preview = if is_video { preview } else { None };
    Some(StoryMedia {
        url,
        fallbacks,
        mime,
        width,
        height,
        preview,
        is_video,
        blurhash,
        thumbhash,
        sha256,
        plain_sha256,
        encryption: None,
        preview_encryption: None,
        preview_sha256: None,
        preview_plain_sha256: None,
    })
}

/// The stories of one creator, oldest first (viewing order).
#[derive(Clone, Debug, PartialEq)]
pub struct StoryGroup {
    pub author: String,
    pub stories: Vec<StoryPost>,
}

impl StoryGroup {
    pub fn latest_timestamp(&self) -> u64 {
        self.stories.last().map(|s| s.created_at).unwrap_or(0)
    }

    /// Index of the first story not in `seen` (0 when all were seen).
    pub fn first_unseen(&self, seen: &dyn Fn(&str) -> bool) -> usize {
        self.stories
            .iter()
            .position(|s| !seen(&s.id))
            .unwrap_or(0)
    }

    pub fn has_unseen(&self, seen: &dyn Fn(&str) -> bool) -> bool {
        self.stories.iter().any(|s| !seen(&s.id))
    }
}

/// All story groups, newest group first.
pub static STORIES: GlobalSignal<Vec<StoryGroup>> = Signal::global(Vec::new);
/// Whether at least one fetch has completed (successfully or not).
pub static STORIES_LOADED: GlobalSignal<bool> = Signal::global(|| false);

/// Monotonic session epoch bumped on logout/reset so in-flight story fetches
/// and view-receipt flushes cannot mutate signals or storage after sign-out.
static SESSION_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn session_generation() -> u64 {
    SESSION_GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

pub(crate) fn bump_session_generation() {
    SESSION_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

/// Reset the stories rail (logout): pure-memory reset (no I/O). Per-pubkey
/// storage keys are removed separately by `receipts::clear(pubkey)`.
pub fn reset() {
    bump_session_generation();
    *STORIES.write() = Vec::new();
    *STORIES_LOADED.write() = false;
    seen::reset();
    receipts::reset_memory();
}

/// Merge public stories with active Close Friends stories (subscribing reactively
/// to both `STORIES` and `CLOSE_FRIENDS_REVISION`, filtering out expired/blocked items).
pub fn merged_story_groups() -> Vec<StoryGroup> {
    let _rev = *crate::stores::close_friends_store::CLOSE_FRIENDS_REVISION.read();
    let _tick = *STORIES_TICK.read();
    let now = now_secs();
    let mut posts: Vec<StoryPost> = STORIES
        .read()
        .iter()
        .flat_map(|g| g.stories.iter().cloned())
        .filter(|s| !s.is_expired(now) && !crate::stores::social::content_policy::is_author_blocked_cached(&s.author))
        .collect();
    for priv_story in crate::stores::close_friends_store::snapshot_active_private_stories() {
        posts.push(StoryPost::from_private_rumor(&priv_story));
    }
    group_stories(posts)
}

/// Remove a story locally (e.g. after deleting one's own story via NIP-09).
pub fn remove_story(story_id: &str) {
    STORIES.with_mut(|groups| {
        for g in groups.iter_mut() {
            g.stories.retain(|s| s.id != story_id);
        }
        groups.retain(|g| !g.stories.is_empty());
    });
    crate::stores::close_friends_store::remove_private_story_local(story_id);
}

/// Route an unwrapped `kind 1417` story view receipt into `receipts`.
pub fn ingest_unwrapped_view_receipt(unwrapped: &nostr::nips::nip59::UnwrappedGift) {
    receipts::ingest_unwrapped_receipt(unwrapped);
}
/// Bumped once a minute so time-dependent UI (expiry) re-renders by itself.
pub static STORIES_TICK: GlobalSignal<u64> = Signal::global(|| 0);

/// Groups stories by creator: per author oldest-first, authors ordered by
/// their newest story. Duplicate event ids keep their first occurrence.
pub fn group_stories(posts: Vec<StoryPost>) -> Vec<StoryGroup> {
    use std::collections::{HashMap, HashSet};
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut by_author: HashMap<String, Vec<StoryPost>> = HashMap::new();
    let mut author_order: Vec<String> = Vec::new();
    for post in posts {
        if !seen_ids.insert(post.id.clone()) {
            continue;
        }
        if !by_author.contains_key(&post.author) {
            author_order.push(post.author.clone());
        }
        by_author
            .entry(post.author.clone())
            .or_default()
            .push(post);
    }
    let mut groups: Vec<StoryGroup> = author_order
        .into_iter()
        .map(|author| {
            let mut stories = by_author.remove(&author).unwrap_or_default();
            stories.sort_compact_by_key(|s| s.created_at);
            StoryGroup { author, stories }
        })
        .collect();
    groups.sort_compact_by_key(|g| std::cmp::Reverse(g.latest_timestamp()));
    groups
}

/// What the rail shows, in order: everyone's groups with the viewer's own
/// separated out and unseen creators first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RailModel {
    pub can_post: bool,
    pub own: Option<StoryGroup>,
    pub others: Vec<StoryGroup>,
}

impl RailModel {
    /// The full-screen viewer plays groups in the rail's order.
    pub fn playlist(&self) -> Vec<StoryGroup> {
        let mut all = Vec::with_capacity(self.others.len() + 1);
        if let Some(own) = &self.own {
            all.push(own.clone());
        }
        all.extend(self.others.iter().cloned());
        all
    }
}

/// Orders groups for the rail: own group out, unseen creators before seen
/// ones, newer before older within each class.
pub fn rail_model(
    groups: Vec<StoryGroup>,
    me: Option<&str>,
    seen: &dyn Fn(&str) -> bool,
) -> RailModel {
    let mut own = None;
    let mut others = Vec::new();
    for group in groups {
        if Some(group.author.as_str()) == me {
            own = Some(group);
        } else {
            others.push(group);
        }
    }
    others.sort_compact_by(|a, b| {
        let unseen = b
            .has_unseen(seen)
            .cmp(&a.has_unseen(seen));
        unseen.then_with(|| b.latest_timestamp().cmp(&a.latest_timestamp()))
    });
    RailModel {
        can_post: me.is_some(),
        own,
        others,
    }
}

/// A freshly published story joins the rail at once, without waiting for a
/// relay to hand the event back.
pub fn add_published(event: &Event) {
    let Some(post) = StoryPost::parse(event) else {
        return;
    };
    STORIES.with_mut(|groups| {
        let mut posts: Vec<StoryPost> = groups
            .iter()
            .flat_map(|g| g.stories.iter().cloned())
            .collect();
        posts.push(post.clone());
        *groups = group_stories(posts);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    fn post(id: &str, author: &str, created_at: u64) -> StoryPost {
        StoryPost {
            id: id.to_string(),
            author: author.to_string(),
            created_at,
            media: StoryMedia {
                url: "https://cdn.example/x.jpg".to_string(),
                fallbacks: Vec::new(),
                mime: None,
                width: Some(100),
                height: Some(200),
                preview: None,
                is_video: false,
                blurhash: None,
                thumbhash: None,
                sha256: None,
                plain_sha256: None,
                encryption: None,
                preview_encryption: None,
                preview_sha256: None,
                preview_plain_sha256: None,
            },
            caption: String::new(),
            overlays: Vec::new(),
            expires_at: Some(created_at + wire::STORY_WINDOW_SECS),
            content_warning: None,
            is_private: false,
            recipients: Vec::new(),
        }
    }

    /// A signed story event with the given kind, media `imeta` fields and
    /// extra tags, created `age_secs` ago and expiring in an hour.
    fn story_event(
        kind: u16,
        imeta: Vec<String>,
        extra: Vec<nostr::event::Tag>,
        age_secs: u64,
    ) -> Event {
        use nostr::event::{EventBuilder, FinalizeEvent};
        let keys = nostr::prelude::Keys::generate();
        let now = now_secs();
        let mut tags = vec![nostr::event::Tag::custom("L", vec![wire::STORY_LABEL])];
        if !imeta.is_empty() {
            tags.push(nostr::event::Tag::custom("imeta", imeta));
        }
        tags.extend(extra);
        tags.push(nostr::event::Tag::expiration(nostr::types::Timestamp::from(
            now + 3600,
        )));
        EventBuilder::new(nostr::event::Kind::Custom(kind), "cap")
            .tags(tags)
            .custom_created_at(nostr::types::Timestamp::from(now - age_secs))
            .finalize(&keys)
            .expect("sign")
    }

    fn seen_none(_: &str) -> bool {
        false
    }

    #[test]
    fn groups_are_per_author_oldest_first_authors_by_newest() {
        let groups = group_stories(vec![
            post("b2", "b", 200),
            post("a1", "a", 100),
            post("b1", "b", 150),
            post("c1", "c", 300),
        ]);
        let order: Vec<(&str, Vec<&str>)> = groups
            .iter()
            .map(|g| {
                (
                    g.author.as_str(),
                    g.stories.iter().map(|s| s.id.as_str()).collect(),
                )
            })
            .collect();
        assert_eq!(
            order,
            vec![("c", vec!["c1"]), ("b", vec!["b1", "b2"]), ("a", vec!["a1"])]
        );
    }

    #[test]
    fn duplicate_ids_are_kept_once() {
        let groups = group_stories(vec![post("x", "a", 100), post("x", "a", 200)]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].stories.len(), 1);
        assert_eq!(groups[0].stories[0].created_at, 100);
    }

    #[test]
    fn expired_stories_are_dropped_at_parse_time() {
        use nostr::event::{EventBuilder, Tag};
        let keys = nostr::prelude::Keys::generate();
        let expired = crate::platform::timestamp::now_secs().saturating_sub(10);
        let event = EventBuilder::new(nostr::event::Kind::Custom(wire::KIND_PICTURE), "")
            .tags(vec![
                Tag::custom("L", vec![wire::STORY_LABEL]),
                Tag::custom("imeta", vec!["url https://cdn.example/x.jpg"]),
                Tag::expiration(nostr::types::Timestamp::from(expired)),
            ])
            .finalize(&keys)
            .expect("sign");
        assert!(StoryPost::parse(&event).is_none());
    }

    #[test]
    fn unexpired_story_parses_with_media_and_overlays() {
        use nostr::event::{EventBuilder, Tag};
        let keys = nostr::prelude::Keys::generate();
        let expires = crate::platform::timestamp::now_secs() + 3600;
        let overlay = wire::StoryText {
            text: "hi #there".to_string(),
            ..Default::default()
        };
        let event = EventBuilder::new(nostr::event::Kind::Custom(wire::KIND_PICTURE), "cap")
            .tags(vec![
                Tag::custom("L", vec![wire::STORY_LABEL]),
                Tag::custom(
                    "imeta",
                    vec![
                        "url https://cdn.example/v.mp4".to_string(),
                        "m video/mp4".to_string(),
                        "dim 1080x1920".to_string(),
                        "image https://cdn.example/p.jpg".to_string(),
                    ],
                ),
                Tag::expiration(nostr::types::Timestamp::from(expires)),
                overlay.to_tag(),
            ])
            .finalize(&keys)
            .expect("sign");
        let post = StoryPost::parse(&event).expect("parses");
        assert_eq!(post.media.url, "https://cdn.example/v.mp4");
        assert!(post.media.is_video);
        assert_eq!(post.media.aspect(), Some(0.5625));
        assert_eq!(post.media.preview.as_deref(), Some("https://cdn.example/p.jpg"));
        assert_eq!(post.overlays, vec![overlay]);
        assert_eq!(post.caption, "cap");
        assert_eq!(post.content_warning, None);
    }

    #[test]
    fn a_kind_22_is_a_video_whatever_its_url_looks_like() {
        // Extension-less Blossom URL, no MIME: the kind decides.
        let event = story_event(
            wire::KIND_SHORT_VIDEO,
            vec!["url https://cdn.example/abc123".to_string()],
            vec![],
            60,
        );
        let post = StoryPost::parse(&event).expect("parses");
        assert!(post.media.is_video);

        // A kind 20 with the same URL is a picture.
        let event = story_event(
            wire::KIND_PICTURE,
            vec!["url https://cdn.example/abc123".to_string()],
            vec![],
            60,
        );
        assert!(!StoryPost::parse(&event).expect("parses").media.is_video);

        // A kind 20 whose MIME or extension says video still is one.
        let event = story_event(
            wire::KIND_PICTURE,
            vec!["url https://cdn.example/x".to_string(), "m video/mp4".to_string()],
            vec![],
            60,
        );
        assert!(StoryPost::parse(&event).expect("parses").media.is_video);
        let event = story_event(
            wire::KIND_PICTURE,
            vec!["url https://cdn.example/x.webm".to_string()],
            vec![],
            60,
        );
        assert!(StoryPost::parse(&event).expect("parses").media.is_video);

        // The bare-`url` fallback follows the same rule.
        let event = story_event(
            wire::KIND_SHORT_VIDEO,
            vec![],
            vec![nostr::event::Tag::custom("url", vec!["https://cdn.example/abc123"])],
            60,
        );
        assert!(StoryPost::parse(&event).expect("parses").media.is_video);
    }

    #[test]
    fn stories_older_than_a_day_are_dropped_even_with_a_future_expiration() {
        let imeta = vec!["url https://cdn.example/x.jpg".to_string()];
        // 23 hours old: kept.
        assert!(StoryPost::parse(&story_event(wire::KIND_PICTURE, imeta.clone(), vec![], 23 * 3600)).is_some());
        // Exactly 24 hours old (and a second more): dropped.
        assert!(StoryPost::parse(&story_event(wire::KIND_PICTURE, imeta.clone(), vec![], wire::STORY_WINDOW_SECS)).is_none());
        assert!(StoryPost::parse(&story_event(wire::KIND_PICTURE, imeta, vec![], wire::STORY_WINDOW_SECS + 1)).is_none());
    }

    #[test]
    fn stories_whose_media_is_not_a_public_https_url_are_dropped() {
        for url in [
            "http://cdn.example/x.jpg",
            "https://localhost/x.jpg",
            "https://127.0.0.1/x.jpg",
            "https://10.0.0.5/x.jpg",
            "https://192.168.1.2/x.jpg",
            "https://169.254.169.254/latest/meta-data",
            "https://[::1]/x.jpg",
            "https://[::]/x.jpg",
            "https://user:pw@cdn.example/x.jpg",
        ] {
            let event = story_event(
                wire::KIND_PICTURE,
                vec![format!("url {url}")],
                vec![],
                60,
            );
            assert!(StoryPost::parse(&event).is_none(), "{url} must be dropped");
        }
        // The bare-`url` fallback is gated the same way.
        let event = story_event(
            wire::KIND_PICTURE,
            vec![],
            vec![nostr::event::Tag::custom("url", vec!["http://cdn.example/x.jpg"])],
            60,
        );
        assert!(StoryPost::parse(&event).is_none());
    }

    #[test]
    fn content_warnings_are_carried_with_their_three_shapes() {
        use nostr::event::Tag;
        let imeta = vec!["url https://cdn.example/x.jpg".to_string()];
        // No tag.
        let post = StoryPost::parse(&story_event(wire::KIND_PICTURE, imeta.clone(), vec![], 60))
            .expect("parses");
        assert_eq!(post.content_warning, None);
        // Tag without a reason.
        let post = StoryPost::parse(&story_event(
            wire::KIND_PICTURE,
            imeta.clone(),
            vec![Tag::custom("content-warning", Vec::<String>::new())],
            60,
        ))
        .expect("parses");
        assert_eq!(post.content_warning, Some(None));
        // Tag with a reason.
        let post = StoryPost::parse(&story_event(
            wire::KIND_PICTURE,
            imeta,
            vec![Tag::custom("content-warning", vec!["sensitive content"])],
            60,
        ))
        .expect("parses");
        assert_eq!(post.content_warning, Some(Some("sensitive content".to_string())));
    }

    #[test]
    fn rail_model_puts_own_group_out_and_unseen_creators_first() {
        let groups = vec![
            StoryGroup { author: "me".to_string(), stories: vec![post("m1", "me", 500)] },
            StoryGroup {
                author: "seen-author".to_string(),
                stories: vec![post("s1", "seen-author", 400)],
            },
            StoryGroup {
                author: "fresh-author".to_string(),
                stories: vec![post("f1", "fresh-author", 100)],
            },
        ];
        let seen = |id: &str| id == "s1";
        let model = rail_model(groups.clone(), Some("me"), &seen);
        assert!(model.can_post);
        assert_eq!(model.own.as_ref().expect("own").author, "me");
        let order: Vec<&str> = model.others.iter().map(|g| g.author.as_str()).collect();
        assert_eq!(order, vec!["fresh-author", "seen-author"]);
        // The playlist starts with the own group.
        assert_eq!(model.playlist().first().map(|g| g.author.as_str()), Some("me"));
        // Nobody logged in: no own group, no posting.
        let guest = rail_model(groups, None, &seen_none);
        assert!(!guest.can_post);
        assert!(guest.own.is_none());
    }

    #[test]
    fn first_unseen_skips_watched_stories() {
        let group = StoryGroup {
            author: "a".to_string(),
            stories: vec![post("1", "a", 1), post("2", "a", 2), post("3", "a", 3)],
        };
        let seen = |id: &str| id == "1" || id == "2";
        assert_eq!(group.first_unseen(&seen), 2);
        assert_eq!(group.first_unseen(&seen_none), 0);
        let all_seen = |_: &str| true;
        assert_eq!(group.first_unseen(&all_seen), 0);
    }

    #[test]
    fn non_public_preview_urls_are_dropped_while_valid_story_keeps_playing() {
        for bad_preview in [
            "http://cdn.example/poster.jpg",
            "https://127.0.0.1/poster.jpg",
            "https://169.254.169.254/latest/meta-data",
            "https://192.168.1.10/poster.jpg",
            "https://user:pass@cdn.example/poster.jpg",
        ] {
            let event = story_event(
                wire::KIND_SHORT_VIDEO,
                vec![
                    "url https://cdn.example/video.mp4".to_string(),
                    format!("image {bad_preview}"),
                ],
                vec![],
                60,
            );
            let post = StoryPost::parse(&event).expect("story itself is valid");
            assert_eq!(
                post.media.preview, None,
                "bad preview {bad_preview} must be stripped"
            );
        }
    }

    #[test]
    fn story_post_is_expired_enforces_24h_window_even_without_expires_at() {
        let mut p = post("s1", "author", 1_000);
        p.expires_at = None;
        assert!(!p.is_expired(1_000 + wire::STORY_WINDOW_SECS - 1));
        assert!(p.is_expired(1_000 + wire::STORY_WINDOW_SECS));
        assert!(p.is_expired(1_000 + wire::STORY_WINDOW_SECS + 10));

        // Explicit earlier NIP-40 expiration still expires early.
        p.expires_at = Some(2_000);
        assert!(!p.is_expired(1_999));
        assert!(p.is_expired(2_000));

        // Explicit far-future expiration cannot extend a story past 24h.
        p.expires_at = Some(1_000 + wire::STORY_WINDOW_SECS * 10);
        assert!(p.is_expired(1_000 + wire::STORY_WINDOW_SECS));
    }
}
