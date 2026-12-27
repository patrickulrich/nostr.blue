//! Cross-vertical UI component ports registered at startup so vertical crates
//! can render shared shell/social modals (`ShareModal`, `HighlightCard`,
//! `MiniMap`, `MobileMenuAvatarTrigger`, `VerseCardModal`) without statically
//! depending on root `nostrblue` or sibling vertical crates.

use std::sync::{LazyLock, Mutex};

use dioxus::prelude::*;
use nostr::event::Event as NostrEvent;
use nostr::nips::nip19::ToBech32;
use nostrblue_core::map_query::MapQuery;
use nostrblue_protocol::event::{first_tag_value, imeta_fields, imeta_tags};
use nostrblue_protocol::places::Point;

// ─── ShareModal Port ────────────────────────────────────────────────────

/// What kind of thing is being shared.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShareKind {
    Podcast,
    PodcastEpisode,
    MusicAlbum,
    MusicTrack,
    RadioStation,
    BibleVerse,
    QuranAyah,
    Group,
    Repository,
    Event(&'static str),
}

impl ShareKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Podcast => "Podcast",
            Self::PodcastEpisode => "Episode",
            Self::MusicAlbum => "Album",
            Self::MusicTrack => "Track",
            Self::RadioStation => "Station",
            Self::BibleVerse => "Bible",
            Self::QuranAyah => "Quran",
            Self::Group => "Group",
            Self::Repository => "Repository",
            Self::Event(label) => label,
        }
    }

    pub fn title(self) -> String {
        match self {
            Self::BibleVerse => "Share Verses".to_string(),
            Self::QuranAyah => "Share Ayahs".to_string(),
            _ => format!("Share {}", self.label()),
        }
    }

    pub fn placeholder(self) -> String {
        match self {
            Self::BibleVerse => "Share your thoughts about these verses...".to_string(),
            Self::QuranAyah => "Share your thoughts about these ayahs...".to_string(),
            _ => format!(
                "Share your thoughts about this {}...",
                self.label().to_lowercase()
            ),
        }
    }

    pub fn passage_button(self) -> Option<&'static str> {
        match self {
            Self::BibleVerse => Some("Add Verse"),
            Self::QuranAyah => Some("Add Ayahs"),
            _ => None,
        }
    }

    pub fn dm_message(self, url: &str) -> String {
        match self {
            Self::BibleVerse => format!("Check out this Bible passage on nostr.blue: {url}"),
            Self::QuranAyah => format!("Check out this Quran passage on nostr.blue: {url}"),
            _ => format!(
                "Check out this {} on nostr.blue: {url}",
                self.label().to_lowercase()
            ),
        }
    }
}

/// Raw image bytes (e.g. a generated SVG verse card) ready to upload to the
/// user's Blossom server on demand when inserted into a Nostr post or sent via DM.
#[derive(Clone, PartialEq)]
pub struct PendingImageAttachment {
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub alt: Option<String>,
    pub dim: Option<(u32, u32)>,
}

/// What is being shared.
#[derive(Clone, PartialEq)]
pub struct ShareTarget {
    pub title: String,
    pub url: String,
    pub kind: ShareKind,
    pub image_url: Option<String>,
    pub text: Option<String>,
    pub nostr_uri: Option<String>,
    pub media_url: Option<String>,
    pub pending_image_attachment: Option<PendingImageAttachment>,
}

impl ShareTarget {
    pub fn new(title: String, url: String, kind: ShareKind, image_url: Option<String>) -> Self {
        Self {
            title,
            url,
            kind,
            image_url,
            text: None,
            nostr_uri: None,
            media_url: None,
            pending_image_attachment: None,
        }
    }

    pub fn with_pending_image(mut self, attachment: PendingImageAttachment) -> Self {
        self.pending_image_attachment = Some(attachment);
        self
    }

    pub fn event(event: &NostrEvent, web_url: Option<String>) -> Self {
        let tag_value = |name: &str| first_tag_value(&event.tags, name);
        let media_url = imeta_tags(event)
            .flat_map(imeta_fields)
            .find_map(|(key, url)| (key == "url").then(|| url.to_string()));
        let reference = if event.kind.is_addressable() {
            event
                .coordinate()
                .and_then(|coordinate| coordinate.to_bech32().ok())
                .or_else(|| event.id.to_bech32().ok())
        } else {
            event.id.to_bech32().ok()
        };
        Self {
            title: tag_value("title").unwrap_or_else(|| "Check out this content".to_string()),
            url: web_url
                .unwrap_or_else(|| nostrblue_core::utils::route_for_kind::share_url_for_event(event)),
            kind: ShareKind::Event(
                nostrblue_core::utils::route_for_kind::content_label_for_event(event),
            ),
            image_url: tag_value("image"),
            text: None,
            nostr_uri: reference.map(|reference| format!("nostr:{reference}")),
            media_url,
            pending_image_attachment: None,
        }
    }

    pub fn content(
        title: String,
        url: String,
        kind: ShareKind,
        image_url: Option<String>,
        text: Option<String>,
    ) -> Self {
        Self {
            text,
            ..Self::new(title, url, kind, image_url)
        }
    }

    pub fn repository(name: String, naddr: String) -> Self {
        let origin = nostrblue_core::stores::settings_store::get_canonical_external_origin();
        Self {
            nostr_uri: Some(format!("nostr:{naddr}")),
            ..Self::new(
                name,
                format!("{origin}/code/repo/{naddr}"),
                ShareKind::Repository,
                None,
            )
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct ShareModalProps {
    pub target: ShareTarget,
    #[props(default)]
    pub show_qr: bool,
    pub on_close: EventHandler<()>,
}

type ShareModalRenderer = fn(ShareModalProps) -> Element;

static SHARE_MODAL_RENDERER: LazyLock<Mutex<Option<ShareModalRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_share_modal_renderer(renderer: ShareModalRenderer) {
    *SHARE_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn ShareModal(props: ShareModalProps) -> Element {
    let renderer = *SHARE_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── MobileMenuAvatarTrigger Port ───────────────────────────────────────

type MobileMenuTriggerRenderer = fn() -> Element;

static MOBILE_MENU_TRIGGER_RENDERER: LazyLock<Mutex<Option<MobileMenuTriggerRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_mobile_menu_trigger_renderer(renderer: MobileMenuTriggerRenderer) {
    *MOBILE_MENU_TRIGGER_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn MobileMenuAvatarTrigger() -> Element {
    let renderer = *MOBILE_MENU_TRIGGER_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(),
        None => rsx! {},
    }
}

// ─── HighlightCard Port ─────────────────────────────────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct HighlightCardProps {
    pub event: NostrEvent,
    #[props(default = false)]
    pub compact_context: bool,
    #[props(default = false)]
    pub show_wot_cue: bool,
    #[props(default = true)]
    pub show_report_banner: bool,
    #[props(default = None)]
    pub replies_count: Option<usize>,
    #[props(default = None)]
    pub on_comment_created: Option<EventHandler<NostrEvent>>,
    #[props(default = None)]
    pub on_deleted: Option<EventHandler<String>>,
}

type HighlightCardRenderer = fn(HighlightCardProps) -> Element;
type HighlightCardSkeletonRenderer = fn() -> Element;

static HIGHLIGHT_CARD_RENDERER: LazyLock<Mutex<Option<HighlightCardRenderer>>> =
    LazyLock::new(|| Mutex::new(None));
static HIGHLIGHT_CARD_SKELETON_RENDERER: LazyLock<Mutex<Option<HighlightCardSkeletonRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_highlight_card_renderer(
    card: HighlightCardRenderer,
    skeleton: HighlightCardSkeletonRenderer,
) {
    *HIGHLIGHT_CARD_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(card);
    *HIGHLIGHT_CARD_SKELETON_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(skeleton);
}

#[component]
pub fn HighlightCard(props: HighlightCardProps) -> Element {
    let renderer = *HIGHLIGHT_CARD_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

#[component]
pub fn HighlightCardSkeleton() -> Element {
    let renderer = *HIGHLIGHT_CARD_SKELETON_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(),
        None => rsx! {},
    }
}

// ─── MiniMap Port ───────────────────────────────────────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct MiniMapProps {
    pub point: Point,
    pub label: String,
    #[props(default)]
    pub query: Option<MapQuery>,
}

type MiniMapRenderer = fn(MiniMapProps) -> Element;

static MINI_MAP_RENDERER: LazyLock<Mutex<Option<MiniMapRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_mini_map_renderer(renderer: MiniMapRenderer) {
    *MINI_MAP_RENDERER.lock().unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn MiniMap(props: MiniMapProps) -> Element {
    let renderer = *MINI_MAP_RENDERER.lock().unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── VerseCardModal Port ────────────────────────────────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct VerseCardModalProps {
    pub verse_text: String,
    pub reference: String,
    #[props(default)]
    pub initial_reflection: Option<String>,
    #[props(default)]
    pub share_url: Option<String>,
    #[props(default = false)]
    pub is_quran: bool,
    pub on_close: EventHandler<()>,
}

type VerseCardModalRenderer = fn(VerseCardModalProps) -> Element;

static VERSE_CARD_MODAL_RENDERER: LazyLock<Mutex<Option<VerseCardModalRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_verse_card_modal_renderer(renderer: VerseCardModalRenderer) {
    *VERSE_CARD_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn VerseCardModal(props: VerseCardModalProps) -> Element {
    let renderer = *VERSE_CARD_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}
