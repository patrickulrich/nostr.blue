//! Stories state: the last 24 hours of story-labeled media events,
//! grouped by creator. See public/docs/stories.md.
//!
//! The store keeps every parsed story it has seen ([`STORIES`]); expiry is
//! enforced where it matters — expired stories are dropped at render time
//! and swept on the next refresh — because relays may keep NIP-40 events
//! longer than the client does.
//!
//! Watched stories ([`seen`]) are device-local only: nothing about who
//! watched what ever leaves the device.

pub mod loader;
pub mod seen;

use crate::utils::stories as wire;
use dioxus::prelude::*;
use nostr::event::Event;
use once_cell::sync::Lazy;
use regex::Regex;

/// One media file of a story (from its `imeta` tag, or a bare `url` tag, or
/// the first media URL in the content — in that order).
#[derive(Clone, Debug, PartialEq)]
pub struct StoryMedia {
    pub url: String,
    pub mime: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Poster/thumbnail image for videos.
    pub preview: Option<String>,
    pub is_video: bool,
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
        static VIDEO_EXT: Lazy<Regex> =
            Lazy::new(|| Regex::new(r"(?i)\.(mp4|mov|webm|m4v|mkv)([?#]|$)").unwrap());
        VIDEO_EXT.is_match(url)
    }
}

/// A single story, parsed from a kind 20/22 event.
#[derive(Clone, Debug, PartialEq)]
pub struct StoryPost {
    pub id: String,
    pub author: String,
    pub created_at: u64,
    pub media: StoryMedia,
    pub caption: String,
    pub overlays: Vec<wire::StoryText>,
    pub expires_at: Option<u64>,
}

impl StoryPost {
    pub fn is_expired(&self, now: u64) -> bool {
        matches!(self.expires_at, Some(exp) if exp <= now)
    }

    /// Extracts the story of an event, when it is one that has not expired.
    pub fn parse(event: &Event) -> Option<Self> {
        if !wire::is_story_event(event) {
            return None;
        }
        let media = parse_media(event)?;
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
        };
        if post.is_expired(now_secs()) {
            return None;
        }
        Some(post)
    }
}

/// The media of a media event: the first usable `imeta`, else the first
/// `url` tag, else the first media URL in the content.
fn parse_media(event: &Event) -> Option<StoryMedia> {
    if let Some(media) = event
        .tags
        .iter()
        .filter(|t| t.kind() == "imeta")
        .find_map(parse_imeta)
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
            mime: None,
            width: None,
            height: None,
            preview: None,
            is_video: StoryMedia::looks_like_video(url, None),
        });
    }
    static CONTENT_URL: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)https?://\S+\.(jpe?g|png|gif|webp|avif|mp4|mov|webm)").unwrap()
    });
    CONTENT_URL
        .find(&event.content)
        .map(|m| StoryMedia {
            url: m.as_str().to_string(),
            mime: None,
            width: None,
            height: None,
            preview: None,
            is_video: StoryMedia::looks_like_video(m.as_str(), None),
        })
}

/// Key/value fields of one `imeta` tag (NIP-92), reduced to what a story
/// renders. Returns `None` when the tag has no usable `url`.
fn parse_imeta(tag: &nostr::event::Tag) -> Option<StoryMedia> {
    let mut url = None;
    let mut mime = None;
    let mut width = None;
    let mut height = None;
    let mut preview = None;
    for field in tag.as_slice().iter().skip(1) {
        let Some((key, value)) = field.split_once(' ') else {
            continue;
        };
        let value = value.trim();
        match key {
            "url" => {
                if !value.is_empty() {
                    url = Some(value.to_string());
                }
            }
            "m" => mime = Some(value.to_string()),
            "dim" => {
                let mut parts = value.splitn(2, 'x');
                if let (Some(w), Some(h)) = (parts.next(), parts.next()) {
                    width = w.parse().ok();
                    height = h.parse().ok();
                }
            }
            "image" | "thumb" if preview.is_none() && value.starts_with("http") => {
                preview = Some(value.to_string());
            }
            _ => {}
        }
    }
    let url = url.filter(|u| u.starts_with("http"))?;
    let is_video = StoryMedia::looks_like_video(&url, mime.as_deref());
    // A photo's poster is meaningless; a video without one is still fine.
    let preview = if is_video { preview } else { None };
    Some(StoryMedia {
        url,
        mime,
        width,
        height,
        preview,
        is_video,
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
/// Bumped once a minute so time-dependent UI (expiry) re-renders by itself.
pub static STORIES_TICK: GlobalSignal<u64> = Signal::global(|| 0);

pub fn now_secs() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64
}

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
            stories.sort_by_key(|s| s.created_at);
            StoryGroup { author, stories }
        })
        .collect();
    groups.sort_by_key(|g| std::cmp::Reverse(g.latest_timestamp()));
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
    others.sort_by(|a, b| {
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
                mime: None,
                width: Some(100),
                height: Some(200),
                preview: None,
                is_video: false,
            },
            caption: String::new(),
            overlays: Vec::new(),
            expires_at: Some(created_at + wire::STORY_WINDOW_SECS),
        }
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
        let expired = (chrono::Utc::now().timestamp() - 10) as u64;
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
        let expires = chrono::Utc::now().timestamp() as u64 + 3600;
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
}
