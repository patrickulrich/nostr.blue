//! Stories wire format: 24-hour expiring picture and video posts.
//! The convention is described in public/docs/stories.md.
//!
//! A story is an ordinary NIP-68 picture (kind 20) or NIP-71 short video
//! (kind 22) event that carries:
//!
//! - a NIP-40 `expiration` tag roughly 24 hours out, and
//! - NIP-32 labels marking it a story:
//!   `["L","nostrblue.story"]` + `["l","story","nostrblue.story"]`, plus the
//!   shared community label `mialuna.story` (same two shapes) so every
//!   story-capable client — ours and others' — recognizes the event.
//!
//! Clients that do not know the labels simply see a normal expiring media
//! event.
//!
//! A story may also carry up to [`STORY_TEXT_MAX_COUNT`] `story-text` tags:
//! pieces of text laid over the media (Instagram-style text stickers). The
//! texts travel as **data, not pixels**, so `#hashtags` inside them stay
//! tappable and are additionally published as `t` tags. Each tag holds a
//! compact JSON object:
//!
//! ```json
//! ["story-text", "{\"t\":\"Sunday #sea\",\"x\":0.5,\"y\":0.4,\"s\":1,\"r\":0,\"c\":\"ffffff\",\"f\":\"bold\",\"b\":\"solid\"}"]
//! ```
//!
//! - `t` the text (max [`STORY_TEXT_MAX_CHARS`] characters)
//! - `x`/`y` its centre as a fraction (0–1) of the media's width/height, so
//!   it lands on the same spot of the picture at any screen size
//! - `s` the size, 1 = [`STORY_TEXT_BASE_SIZE_PCT`] of the media's width
//! - `r` the rotation in radians
//! - `c` the colour as `rrggbb`
//! - `f` the font (`classic`, `bold`, `serif`, `mono`, `italic`)
//! - `b` the background (`none`, `solid`, `veil`)
//!
//! Readers must treat every value as hostile input: numbers are clamped,
//! unknown fonts/backgrounds fall back to the default, and a tag that is not
//! valid JSON or has no text is ignored.

use nostr::event::Tag;
use std::sync::LazyLock;
use regex::Regex;

/// Label namespace owned by nostr.blue (`L` label + `l` labeled value).
pub const STORY_LABEL: &str = "nostrblue.story";
/// Shared community label used for cross-client story interop.
pub const STORY_LABEL_SHARED: &str = "mialuna.story";
/// Colon-delimited community story label variant (`["l", "mialuna:story"]`).
pub const STORY_LABEL_SHARED_COLON: &str = "mialuna:story";
/// Every `L` label value that marks a story. Fetch filters use both.
pub const STORY_LABELS: [&str; 2] = [STORY_LABEL_SHARED, STORY_LABEL];

/// How long a story lives, in seconds.
pub const STORY_WINDOW_SECS: u64 = 24 * 60 * 60;

/// NIP-68 picture kind.
pub const KIND_PICTURE: u16 = 20;
/// NIP-71 short-form portrait video kind.
pub const KIND_SHORT_VIDEO: u16 = 22;

pub const STORY_TEXT_TAG: &str = "story-text";
pub const STORY_TEXT_MAX_COUNT: usize = 8;
pub const STORY_TEXT_MAX_CHARS: usize = 200;
pub const STORY_TEXT_MIN_SCALE: f64 = 0.4;
pub const STORY_TEXT_MAX_SCALE: f64 = 5.0;
/// Base letter size as a fraction of the media width at scale 1.
pub const STORY_TEXT_BASE_SIZE_PCT: f64 = 0.062;
/// Widest a text sticker may grow, as a fraction of the media width.
pub const STORY_TEXT_MAX_WIDTH_PCT: f64 = 0.86;

const MAX_ROTATION: f64 = std::f64::consts::TAU;

/// How the letters of a story text are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoryTextFont {
    Classic,
    Bold,
    Serif,
    Mono,
    Italic,
}

impl StoryTextFont {
    pub const ALL: [StoryTextFont; 5] = [
        StoryTextFont::Classic,
        StoryTextFont::Bold,
        StoryTextFont::Serif,
        StoryTextFont::Mono,
        StoryTextFont::Italic,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            StoryTextFont::Classic => "classic",
            StoryTextFont::Bold => "bold",
            StoryTextFont::Serif => "serif",
            StoryTextFont::Mono => "mono",
            StoryTextFont::Italic => "italic",
        }
    }

    pub fn from_label(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|f| f.as_str() == s)
    }
}

/// What sits behind the letters of a story text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoryTextBackground {
    None,
    Solid,
    Veil,
}

impl StoryTextBackground {
    pub const ALL: [StoryTextBackground; 3] = [
        StoryTextBackground::None,
        StoryTextBackground::Solid,
        StoryTextBackground::Veil,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            StoryTextBackground::None => "none",
            StoryTextBackground::Solid => "solid",
            StoryTextBackground::Veil => "veil",
        }
    }

    pub fn from_label(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|b| b.as_str() == s)
    }
}

/// A piece of text laid over a story's media. See the module docs for the
/// wire format; every constructor input is clamped before it reaches the
/// wire and every parsed value is clamped before it reaches the screen.
#[derive(Clone, Debug, PartialEq)]
pub struct StoryText {
    pub text: String,
    /// Centre of the text as a fraction of the media width (0–1).
    pub x: f64,
    /// Centre of the text as a fraction of the media height (0–1).
    pub y: f64,
    /// Size relative to [`STORY_TEXT_BASE_SIZE_PCT`].
    pub scale: f64,
    /// Rotation in radians, clockwise.
    pub rotation: f64,
    /// Opaque `0xRRGGBB` colour of the letters (or of the solid pill).
    pub color: u32,
    pub font: StoryTextFont,
    pub background: StoryTextBackground,
}

impl Default for StoryText {
    fn default() -> Self {
        Self {
            text: String::new(),
            x: 0.5,
            y: 0.5,
            scale: 1.0,
            rotation: 0.0,
            color: 0xFFFFFF,
            font: StoryTextFont::Classic,
            background: StoryTextBackground::None,
        }
    }
}

impl StoryText {
    /// Control characters (other than a line break) have no place in a label.
    fn strip_control_chars(s: &str) -> String {
        s.chars().filter(|&c| c == '\n' || !c.is_control()).collect()
    }

    /// The text trimmed, without control characters, capped to
    /// [`STORY_TEXT_MAX_CHARS`] characters.
    pub fn clean_text(raw: &str) -> String {
        let text = Self::strip_control_chars(raw).trim().to_string();
        if text.chars().count() <= STORY_TEXT_MAX_CHARS {
            return text;
        }
        text.chars()
            .take(STORY_TEXT_MAX_CHARS)
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    fn round4(v: f64) -> f64 {
        (v * 10_000.0).round() / 10_000.0
    }

    /// The compact JSON payload of the `story-text` tag.
    pub fn to_json(&self) -> String {
        serde_json::json!({
            "t": Self::clean_text(&self.text),
            "x": Self::round4(self.x.clamp(0.0, 1.0)),
            "y": Self::round4(self.y.clamp(0.0, 1.0)),
            "s": Self::round4(self.scale.clamp(STORY_TEXT_MIN_SCALE, STORY_TEXT_MAX_SCALE)),
            "r": Self::round4(self.rotation.clamp(-MAX_ROTATION, MAX_ROTATION)),
            "c": format!("{:06x}", self.color & 0xFFFFFF),
            "f": self.font.as_str(),
            "b": self.background.as_str(),
        })
        .to_string()
    }

    /// The `["story-text", …]` tag for this sticker.
    pub fn to_tag(&self) -> Tag {
        Tag::custom(STORY_TEXT_TAG, vec![self.to_json()])
    }

    /// Reads one `story-text` tag value, or `None` when it is not usable.
    pub fn parse(raw: &str) -> Option<Self> {
        let json: serde_json::Value = serde_json::from_str(raw).ok()?;
        let json = json.as_object()?;
        let text = Self::clean_text(json.get("t")?.as_str()?);
        if text.is_empty() {
            return None;
        }
        Some(Self {
            text,
            x: clamp_num(json.get("x"), 0.5, 0.0, 1.0),
            y: clamp_num(json.get("y"), 0.5, 0.0, 1.0),
            scale: clamp_num(
                json.get("s"),
                1.0,
                STORY_TEXT_MIN_SCALE,
                STORY_TEXT_MAX_SCALE,
            ),
            rotation: clamp_num(json.get("r"), 0.0, -MAX_ROTATION, MAX_ROTATION),
            color: json
                .get("c")
                .and_then(|v| v.as_str())
                .and_then(|s| u32::from_str_radix(s, 16).ok())
                .map(|c| c & 0xFFFFFF)
                .unwrap_or(0xFFFFFF),
            font: json
                .get("f")
                .and_then(|v| v.as_str())
                .and_then(StoryTextFont::from_label)
                .unwrap_or(StoryTextFont::Classic),
            background: json
                .get("b")
                .and_then(|v| v.as_str())
                .and_then(StoryTextBackground::from_label)
                .unwrap_or(StoryTextBackground::None),
        })
    }
}

fn clamp_num(value: Option<&serde_json::Value>, fallback: f64, min: f64, max: f64) -> f64 {
    match value {
        Some(serde_json::Value::Number(n)) => match n.as_f64() {
            Some(v) if v.is_finite() => v.clamp(min, max),
            _ => fallback,
        },
        _ => fallback,
    }
}

/// Whether an event's tags mark it as a story (either label namespace,
/// `["l","story",…]`, or the bare `["l","mialuna.story"]` / `["l","mialuna:story"]`
/// community label variants).
pub fn has_story_label(tags: &[Tag]) -> bool {
    tags.iter().any(|tag| {
        let kind = tag.kind();
        if kind == "L" {
            matches!(
                tag.content(),
                Some(STORY_LABEL) | Some(STORY_LABEL_SHARED) | Some(STORY_LABEL_SHARED_COLON)
            )
        } else if kind == "l" {
            matches!(
                tag.content(),
                Some("story") | Some(STORY_LABEL_SHARED) | Some(STORY_LABEL_SHARED_COLON)
            )
        } else {
            false
        }
    })
}

/// Whether `(kind, tags)` represent a story (works for both signed `Event`
/// and unsigned gift-wrapped `UnsignedEvent` rumors).
pub fn is_story_tags(kind: u16, tags: &[Tag]) -> bool {
    (kind == KIND_PICTURE || kind == KIND_SHORT_VIDEO) && has_story_label(tags)
}

/// Whether the event is a story: kind 20/22 media carrying the story labels.
pub fn is_story_event(event: &nostr::event::Event) -> bool {
    is_story_tags(event.kind.as_u16(), &event.tags)
}

/// Remove every story from `events`, in place; returns how many went.
///
/// The one exclusion the grids and feeds use. The rail includes what
/// [`is_story_event`] matches and this removes the same events, so the two
/// cannot disagree. `expiration` is a freshness rule, never identity: a
/// labelled kind 20/22 event is a story whichever client wrote the label,
/// and a kind 20 event that merely expires is a photo.
pub fn without_stories(events: &mut Vec<nostr::event::Event>) -> usize {
    let before = events.len();
    events.retain(|event| !is_story_event(event));
    before - events.len()
}

/// The text stickers of a story given its kind and tags, at most
/// [`STORY_TEXT_MAX_COUNT`]. Non-stories carry none.
pub fn overlays_from_tags(kind: u16, tags: &[Tag]) -> Vec<StoryText> {
    if !is_story_tags(kind, tags) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for tag in tags.iter() {
        if tag.kind() == STORY_TEXT_TAG
            && let Some(raw) = tag.content()
                && let Some(text) = StoryText::parse(raw) {
                    out.push(text);
                    if out.len() == STORY_TEXT_MAX_COUNT {
                        break;
                    }
                }
    }
    out
}

/// The text stickers of a story event, at most [`STORY_TEXT_MAX_COUNT`].
/// Events that are not stories carry none.
pub fn overlays(event: &nostr::event::Event) -> Vec<StoryText> {
    overlays_from_tags(event.kind.as_u16(), &event.tags)
}

/// The story label tags written on every published story: both namespaces,
/// uppercase label + lowercase labeled value, for cross-client discovery.
pub fn label_tags() -> Vec<Tag> {
    vec![
        Tag::custom("L", vec![STORY_LABEL]),
        Tag::custom("l", vec!["story", STORY_LABEL]),
        Tag::custom("L", vec![STORY_LABEL_SHARED]),
        Tag::custom("l", vec!["story", STORY_LABEL_SHARED]),
    ]
}

/// The kind a story uses for its media: 22 for video, 20 for pictures.
pub fn story_kind(is_video: bool) -> nostr::event::Kind {
    if is_video {
        nostr::event::Kind::Custom(KIND_SHORT_VIDEO)
    } else {
        nostr::event::Kind::Custom(KIND_PICTURE)
    }
}

/// Extracts lowercase hashtags (`#` + letters/marks/digits/`_` of any script,
/// not glued to a previous word) from the given texts, deduplicated, first
/// occurrence first.
pub fn extract_hashtags(texts: &[&str]) -> Vec<String> {
    static HASHTAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?u)(?:^|[\s(\[{])(#[\p{L}\p{M}\p{N}_]+)").unwrap());
    let mut out: Vec<String> = Vec::new();
    for text in texts {
        for cap in HASHTAG.captures_iter(text) {
            let Some(found) = cap.get(1) else { continue };
            let tag = found.as_str().trim_start_matches('#').to_lowercase();
            if !tag.is_empty() && !out.contains(&tag) {
                out.push(tag);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent};

    fn signed_event(kind: u16, tags: Vec<Tag>) -> nostr::event::Event {
        let keys = nostr::prelude::Keys::generate();
        EventBuilder::new(nostr::event::Kind::Custom(kind), "")
            .tags(tags)
            .finalize(&keys)
            .expect("sign")
    }

    #[test]
    fn story_text_survives_a_round_trip_through_its_tag() {
        let original = StoryText {
            text: "Sunday #sea".to_string(),
            x: 0.5,
            y: 0.4,
            scale: 1.0,
            rotation: 0.0,
            color: 0xFFFFFF,
            font: StoryTextFont::Bold,
            background: StoryTextBackground::Solid,
        };
        let parsed = StoryText::parse(&original.to_json()).expect("parses");
        assert_eq!(parsed, original);
        let tag = original.to_tag();
        assert_eq!(tag.kind(), STORY_TEXT_TAG);
        // The documented example decodes to the same shape.
        let golden = r#"{"t":"Sunday #sea","x":0.5,"y":0.4,"s":1,"r":0,"c":"ffffff","f":"bold","b":"solid"}"#;
        assert_eq!(StoryText::parse(golden), Some(parsed));
    }

    #[test]
    fn a_hostile_tag_is_clamped_never_trusted() {
        let hostile = serde_json::json!({
            "t": "\u{0007}hello\u{0000}world",
            "x": -42.0,
            "y": 99.0,
            "s": 1e9,
            "r": f64::NAN,
            "c": "zzzzzz",
            "f": "comic-sans",
            "b": "lava",
        })
        .to_string();
        let parsed = StoryText::parse(&hostile).expect("parses");
        assert_eq!(parsed.text, "helloworld");
        assert_eq!(parsed.x, 0.0);
        assert_eq!(parsed.y, 1.0);
        assert_eq!(parsed.scale, STORY_TEXT_MAX_SCALE);
        assert_eq!(parsed.rotation, 0.0);
        assert_eq!(parsed.color, 0xFFFFFF);
        assert_eq!(parsed.font, StoryTextFont::Classic);
        assert_eq!(parsed.background, StoryTextBackground::None);
    }

    #[test]
    fn garbage_and_empty_texts_are_dropped() {
        assert!(StoryText::parse("not json").is_none());
        assert!(StoryText::parse("[]").is_none());
        assert!(StoryText::parse(r#"{"t":"   "}"#).is_none());
        assert!(StoryText::parse(r#"{"x":0.5}"#).is_none());
        // Non-finite numbers fall back to the defaults.
        let parsed =
            StoryText::parse(r#"{"t":"hi","x":"big","s":true}"#).expect("parses");
        assert_eq!(parsed.x, 0.5);
        assert_eq!(parsed.scale, 1.0);
    }

    #[test]
    fn control_characters_are_removed_but_line_breaks_stay() {
        assert_eq!(StoryText::clean_text("a\u{0001}b\nc "), "ab\nc");
    }

    #[test]
    fn text_is_capped_to_max_chars() {
        let long = "x".repeat(STORY_TEXT_MAX_CHARS + 10);
        assert_eq!(
            StoryText::clean_text(&long).chars().count(),
            STORY_TEXT_MAX_CHARS
        );
    }

    #[test]
    fn at_most_max_count_overlays_are_read() {
        let tags: Vec<Tag> = (0..STORY_TEXT_MAX_COUNT + 3)
            .map(|i| {
                StoryText {
                    text: format!("t{i}"),
                    ..Default::default()
                }
                .to_tag()
            })
            .collect();
        let event = signed_event(
            KIND_PICTURE,
            [label_tags(), tags].concat(),
        );
        assert_eq!(overlays(&event).len(), STORY_TEXT_MAX_COUNT);
    }

    #[test]
    fn a_plain_photo_ignores_story_text_tags() {
        let tag = StoryText {
            text: "hello".to_string(),
            ..Default::default()
        }
        .to_tag();
        let event = signed_event(KIND_PICTURE, vec![tag]);
        assert!(!is_story_event(&event));
        assert!(overlays(&event).is_empty());
    }

    #[test]
    fn stories_are_detected_by_either_label_namespace() {
        for labels in [
            vec![Tag::custom("L", vec![STORY_LABEL])],
            vec![Tag::custom("L", vec![STORY_LABEL_SHARED])],
            vec![Tag::custom("L", vec![STORY_LABEL_SHARED_COLON])],
            vec![Tag::custom("l", vec!["story", "some.other.client"])],
            vec![Tag::custom("l", vec![STORY_LABEL_SHARED])],
            vec![Tag::custom("l", vec![STORY_LABEL_SHARED_COLON])],
        ] {
            let event = signed_event(KIND_PICTURE, labels.clone());
            assert!(is_story_event(&event));
            let video_event = signed_event(KIND_SHORT_VIDEO, labels);
            assert!(is_story_event(&video_event));
        }
        // Wrong kind or no label: not a story.
        assert!(!is_story_event(&signed_event(1, label_tags())));
        assert!(!is_story_event(&signed_event(
            1,
            vec![Tag::custom("l", vec![STORY_LABEL_SHARED_COLON])],
        )));
        assert!(!is_story_event(&signed_event(KIND_PICTURE, vec![])));
    }

    #[test]
    fn without_stories_removes_labelled_media_and_keeps_everything_else() {
        let future = nostr::types::Timestamp::now().as_secs() + 3600;
        let expiration = Tag::expiration(nostr::types::Timestamp::from(future));
        // A story is a story without an expiration tag: grids drop it, the
        // rail's own predicate admits it.
        let labelled_no_expiry = signed_event(KIND_PICTURE, label_tags());
        // A kind 20 that merely expires is a photo: grids keep it, the rail
        // does not want it.
        let expiring_photo = signed_event(KIND_PICTURE, vec![expiration.clone()]);
        // An expiring text note is a note.
        let expiring_note = signed_event(1, vec![expiration.clone()]);
        // A short video with the shared label is a story.
        let labelled_video = signed_event(KIND_SHORT_VIDEO, vec![Tag::custom("L", vec![STORY_LABEL_SHARED])]);
        // A plain photo.
        let photo = signed_event(KIND_PICTURE, vec![Tag::custom("imeta", vec!["url https://cdn.example/x.jpg"])]);

        // The rail's predicate agrees on every one of them (checked before
        // the grid comparison moves the events).
        assert!(is_story_event(&labelled_no_expiry));
        assert!(is_story_event(&labelled_video));
        assert!(!is_story_event(&expiring_photo));
        assert!(!is_story_event(&expiring_note));

        let mut grid = vec![
            labelled_no_expiry.clone(),
            expiring_photo.clone(),
            expiring_note.clone(),
            labelled_video.clone(),
            photo.clone(),
        ];
        let removed = without_stories(&mut grid);
        assert_eq!(removed, 2, "the two labelled media events");
        assert_eq!(grid, vec![expiring_photo, expiring_note, photo]);

        let mut empty: Vec<nostr::event::Event> = Vec::new();
        assert_eq!(without_stories(&mut empty), 0);
    }

    #[test]
    fn hashtags_of_every_script_are_extracted_lowercase_and_deduplicated() {
        let tags = extract_hashtags(&["Hello #World and #città", "#東京 #world #_under"]);
        assert_eq!(tags, vec!["world", "città", "東京", "_under"]);
        // Glued to a word: not a hashtag.
        assert!(extract_hashtags(&["https://example.com/#anchor"]).is_empty());
        assert!(extract_hashtags(&["word#tag"]).is_empty());
    }

    #[test]
    fn label_tags_cover_both_namespaces() {
        let tags = label_tags();
        assert_eq!(tags.len(), 4);
        assert!(tags.contains(&Tag::custom("L", vec![STORY_LABEL])));
        assert!(tags.contains(&Tag::custom("l", vec!["story", STORY_LABEL])));
        assert!(tags.contains(&Tag::custom("L", vec![STORY_LABEL_SHARED])));
        assert!(tags.contains(&Tag::custom("l", vec!["story", STORY_LABEL_SHARED])));
    }
}
