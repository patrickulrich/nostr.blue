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

// ─── LoginModal Port ────────────────────────────────────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct LoginModalProps {
    pub on_close: EventHandler<()>,
}

type LoginModalRenderer = fn(LoginModalProps) -> Element;

static LOGIN_MODAL_RENDERER: LazyLock<Mutex<Option<LoginModalRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_login_modal_renderer(renderer: LoginModalRenderer) {
    *LOGIN_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn LoginModal(props: LoginModalProps) -> Element {
    let renderer = *LOGIN_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── ZapModal Port ──────────────────────────────────────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct ZapModalProps {
    pub recipient_pubkey: String,
    pub recipient_name: String,
    pub lud16: Option<String>,
    pub lud06: Option<String>,
    pub event_id: Option<String>,
    #[props(default)]
    pub initial_amount: Option<u64>,
    #[props(default)]
    pub relay_hints: Option<Vec<String>>,
    #[props(default)]
    pub extra_tags: Vec<nostr::event::Tag>,
    #[props(default)]
    pub min_amount: Option<u64>,
    #[props(default)]
    pub max_amount: Option<u64>,
    #[props(default = false)]
    pub lightning_only: bool,
    #[props(default)]
    pub subtitle: Option<String>,
    #[props(default)]
    pub zap_splits: Vec<nostrblue_protocol::zap_splits::ZapSplit>,
    #[props(default)]
    pub zapraiser_target_sats: Option<u64>,
    #[props(default = 0)]
    pub zapraiser_raised_sats: u64,
    #[props(default)]
    pub target_coordinate: Option<String>,
    #[props(default)]
    pub target_kind: Option<u16>,
    #[props(default)]
    pub initial_asset: Option<nostrblue_core::services::payments::asset::PaymentAsset>,
    #[props(default)]
    pub on_success: Option<EventHandler<()>>,
    pub on_close: EventHandler<()>,
}

type ZapModalRenderer = fn(ZapModalProps) -> Element;

static ZAP_MODAL_RENDERER: LazyLock<Mutex<Option<ZapModalRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_zap_modal_renderer(renderer: ZapModalRenderer) {
    *ZAP_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn ZapModal(props: ZapModalProps) -> Element {
    let renderer = *ZAP_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── AttestationSummaryPill Port ────────────────────────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct AttestationSummaryPillProps {
    pub assertion_ref: nostrblue_protocol::attestations::AssertionRef,
    pub assertion_kind: u16,
    #[props(default = false)]
    pub fetch_on_mount: bool,
    #[props(default = false)]
    pub compact: bool,
}

type AttestationSummaryPillRenderer = fn(AttestationSummaryPillProps) -> Element;

static ATTESTATION_SUMMARY_PILL_RENDERER: LazyLock<Mutex<Option<AttestationSummaryPillRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_attestation_summary_pill_renderer(renderer: AttestationSummaryPillRenderer) {
    *ATTESTATION_SUMMARY_PILL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn AttestationSummaryPill(props: AttestationSummaryPillProps) -> Element {
    let renderer = *ATTESTATION_SUMMARY_PILL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── ContentMenu Port ───────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ContentMenuType {
    Article,
    Product,
    Place,
    Wiki,
    Recipe,
    Publication,
    Citation,
}

#[derive(Props, Clone, PartialEq)]
pub struct ContentMenuProps {
    pub content_type: ContentMenuType,
    pub author_pubkey: String,
    pub naddr: String,
    #[props(default)]
    pub event_id: Option<String>,
    #[props(default)]
    pub title: Option<String>,
    #[props(default)]
    pub assertion_ref: Option<nostrblue_protocol::attestations::AssertionRef>,
}

type ContentMenuRenderer = fn(ContentMenuProps) -> Element;

static CONTENT_MENU_RENDERER: LazyLock<Mutex<Option<ContentMenuRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_content_menu_renderer(renderer: ContentMenuRenderer) {
    *CONTENT_MENU_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn ContentMenu(props: ContentMenuProps) -> Element {
    let renderer = *CONTENT_MENU_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── Pinboards Ports (PinSaveButton & DomainBoardsRail) ─────────────────

#[derive(Clone, Debug, PartialEq)]
pub enum PinReferencePort {
    Event {
        id: String,
        relay_hint: Option<String>,
    },
    Coordinate {
        address: String,
        relay_hint: Option<String>,
    },
    External {
        content: nostrblue_protocol::nips::nip73::ExternalContentId,
        hint: Option<String>,
    },
}

#[derive(Props, Clone, PartialEq)]
pub struct PinSaveButtonProps {
    pub content_type: nostrblue_protocol::pinboards::PinContentType,
    pub reference: PinReferencePort,
    #[props(default)]
    pub title: Option<String>,
    #[props(default)]
    pub image: Option<String>,
    #[props(default)]
    pub geo: Option<nostrblue_protocol::pinboards::PinGeoHint>,
    #[props(default)]
    pub domain_preset: Option<nostrblue_protocol::pinboards::BoardDomainId>,
    #[props(default)]
    pub initial_tags: Vec<String>,
    #[props(default)]
    pub label: Option<String>,
    #[props(default)]
    pub saved_label: Option<String>,
    #[props(default = false)]
    pub icon_only: bool,
    #[props(default)]
    pub class: Option<String>,
}

type PinSaveButtonRenderer = fn(PinSaveButtonProps) -> Element;

static PIN_SAVE_BUTTON_RENDERER: LazyLock<Mutex<Option<PinSaveButtonRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_pin_save_button_renderer(renderer: PinSaveButtonRenderer) {
    *PIN_SAVE_BUTTON_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn PinSaveButton(props: PinSaveButtonProps) -> Element {
    let renderer = *PIN_SAVE_BUTTON_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct DomainBoardsRailProps {
    pub domain: nostrblue_protocol::pinboards::BoardDomainId,
    #[props(default)]
    pub heading: Option<String>,
    #[props(default)]
    pub subtitle: Option<String>,
    #[props(default = 12)]
    pub limit: usize,
    #[props(default = true)]
    pub hide_when_empty: bool,
}

type DomainBoardsRailRenderer = fn(DomainBoardsRailProps) -> Element;

static DOMAIN_BOARDS_RAIL_RENDERER: LazyLock<Mutex<Option<DomainBoardsRailRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_domain_boards_rail_renderer(renderer: DomainBoardsRailRenderer) {
    *DOMAIN_BOARDS_RAIL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn DomainBoardsRail(props: DomainBoardsRailProps) -> Element {
    let renderer = *DOMAIN_BOARDS_RAIL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── ScruplePayCheckoutModal Port ───────────────────────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct ScruplePayCheckoutModalProps {
    pub open: Signal<bool>,
    pub origin: String,
    pub invoice_id: String,
    #[props(default)]
    pub expected_grains: Option<u64>,
    pub on_close: EventHandler<()>,
    #[props(default)]
    pub on_settled: Option<EventHandler<(String, String)>>,
}

type ScruplePayCheckoutModalRenderer = fn(ScruplePayCheckoutModalProps) -> Element;

static SCRUPLEPAY_CHECKOUT_MODAL_RENDERER: LazyLock<
    Mutex<Option<ScruplePayCheckoutModalRenderer>>,
> = LazyLock::new(|| Mutex::new(None));

pub fn register_scruplepay_checkout_modal_renderer(renderer: ScruplePayCheckoutModalRenderer) {
    *SCRUPLEPAY_CHECKOUT_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn ScruplePayCheckoutModal(props: ScruplePayCheckoutModalProps) -> Element {
    let renderer = *SCRUPLEPAY_CHECKOUT_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── ReplyComposer Port ─────────────────────────────────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct ReplyComposerProps {
    pub target: NostrEvent,
    #[props(default = None)]
    pub root_event: Option<NostrEvent>,
    pub on_close: EventHandler<()>,
    pub on_success: EventHandler<NostrEvent>,
}

type ReplyComposerRenderer = fn(ReplyComposerProps) -> Element;

static REPLY_COMPOSER_RENDERER: LazyLock<Mutex<Option<ReplyComposerRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_reply_composer_renderer(renderer: ReplyComposerRenderer) {
    *REPLY_COMPOSER_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn ReplyComposer(props: ReplyComposerProps) -> Element {
    let renderer = *REPLY_COMPOSER_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── NostrMentionDialog Port ────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MentionSelection {
    pub uri: String,
}

#[derive(Props, Clone, PartialEq)]
pub struct NostrMentionDialogProps {
    pub open: Signal<bool>,
    pub on_select: EventHandler<MentionSelection>,
}

type NostrMentionDialogRenderer = fn(NostrMentionDialogProps) -> Element;

static NOSTR_MENTION_DIALOG_RENDERER: LazyLock<Mutex<Option<NostrMentionDialogRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_nostr_mention_dialog_renderer(renderer: NostrMentionDialogRenderer) {
    *NOSTR_MENTION_DIALOG_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn NostrMentionDialog(props: NostrMentionDialogProps) -> Element {
    let renderer = *NOSTR_MENTION_DIALOG_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── EventReactionButton Port ───────────────────────────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct EventReactionButtonProps {
    pub event_id: String,
    pub author_pubkey: String,
    pub has_signer: bool,
    #[props(default = "h-4 w-4".to_string())]
    pub icon_class: String,
    #[props(default = String::new())]
    pub button_class: String,
    #[props(default = "text-xs".to_string())]
    pub count_class: String,
    /// When `true`, renders a rounded pill toggle button (e.g. Custom NIP engagement bar).
    #[props(default = false)]
    pub pill_style: bool,
    /// Optional coordinate-level reaction floor (e.g. NIP-23 `#a` reactions).
    #[props(default = 0)]
    pub min_like_count: usize,
}

type EventReactionButtonRenderer = fn(EventReactionButtonProps) -> Element;

static EVENT_REACTION_BUTTON_RENDERER: LazyLock<Mutex<Option<EventReactionButtonRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_event_reaction_button_renderer(renderer: EventReactionButtonRenderer) {
    *EVENT_REACTION_BUTTON_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn EventReactionButton(props: EventReactionButtonProps) -> Element {
    let renderer = *EVENT_REACTION_BUTTON_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── CoordinateCommentsSection Port ─────────────────────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct CoordinateCommentsSectionProps {
    pub root: NostrEvent,
    #[props(default)]
    pub coordinate: Option<nostr::nips::nip01::Coordinate>,
    #[props(default)]
    pub reply_root: Option<NostrEvent>,
    /// Optional signal where the parent writes a newly posted reply event;
    /// the host wrapper consumes it via `.take()` and appends to the live thread.
    #[props(default)]
    pub pending_reply: Option<Signal<Option<NostrEvent>>>,
    /// Optional callback invoked when the known comment total changes.
    #[props(default)]
    pub on_count_change: Option<EventHandler<usize>>,
    #[props(default = None)]
    pub cached_muted_posts: Option<std::rc::Rc<std::collections::HashSet<String>>>,
    #[props(default = None)]
    pub cached_blocked_users: Option<std::rc::Rc<std::collections::HashSet<String>>>,
    #[props(default = None)]
    pub cached_muted_words: Option<std::rc::Rc<std::collections::HashSet<String>>>,
    #[props(default)]
    pub trailing: Option<Element>,
}

type CoordinateCommentsSectionRenderer = fn(CoordinateCommentsSectionProps) -> Element;

static COORDINATE_COMMENTS_SECTION_RENDERER: LazyLock<
    Mutex<Option<CoordinateCommentsSectionRenderer>>,
> = LazyLock::new(|| Mutex::new(None));

pub fn register_coordinate_comments_section_renderer(renderer: CoordinateCommentsSectionRenderer) {
    *COORDINATE_COMMENTS_SECTION_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn CoordinateCommentsSection(props: CoordinateCommentsSectionProps) -> Element {
    let renderer = *COORDINATE_COMMENTS_SECTION_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── PinToBoardModal & Pin State Port ───────────────────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct PinToBoardModalProps {
    pub content_type: nostrblue_protocol::pinboards::PinContentType,
    pub reference: PinReferencePort,
    #[props(default)]
    pub title: Option<String>,
    #[props(default)]
    pub image: Option<String>,
    #[props(default)]
    pub geo: Option<nostrblue_protocol::pinboards::PinGeoHint>,
    #[props(default)]
    pub domain_preset: Option<nostrblue_protocol::pinboards::BoardDomainId>,
    #[props(default)]
    pub initial_tags: Vec<String>,
    pub on_close: EventHandler<()>,
    #[props(default)]
    pub on_success: Option<EventHandler<()>>,
}

type PinToBoardModalRenderer = fn(PinToBoardModalProps) -> Element;

static PIN_TO_BOARD_MODAL_RENDERER: LazyLock<Mutex<Option<PinToBoardModalRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_pin_to_board_modal_renderer(renderer: PinToBoardModalRenderer) {
    *PIN_TO_BOARD_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn PinToBoardModal(props: PinToBoardModalProps) -> Element {
    let renderer = *PIN_TO_BOARD_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

type TargetPinnedChecker = fn(&PinReferencePort) -> bool;

static TARGET_PINNED_CHECKER: LazyLock<Mutex<Option<TargetPinnedChecker>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_target_pinned_checker(checker: TargetPinnedChecker) {
    *TARGET_PINNED_CHECKER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(checker);
}

pub fn is_target_pinned_reactive(reference: &PinReferencePort) -> bool {
    let checker = *TARGET_PINNED_CHECKER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    checker.is_some_and(|f| f(reference))
}

// ─── TermsAcceptanceModal Port ──────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermsPort {
    Cashu,
    Scruple,
    Bch,
    Spark,
    MostroTrading,
}

#[derive(Props, Clone, PartialEq)]
pub struct TermsAcceptanceModalProps {
    pub terms: TermsPort,
    pub on_accept: EventHandler<()>,
}

type TermsAcceptanceModalRenderer = fn(TermsAcceptanceModalProps) -> Element;

static TERMS_ACCEPTANCE_MODAL_RENDERER: LazyLock<Mutex<Option<TermsAcceptanceModalRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_terms_acceptance_modal_renderer(renderer: TermsAcceptanceModalRenderer) {
    *TERMS_ACCEPTANCE_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn TermsAcceptanceModal(props: TermsAcceptanceModalProps) -> Element {
    let renderer = *TERMS_ACCEPTANCE_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── SettingsShell Port ─────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsCategoryPort {
    Account,
    Payments,
    Relays,
    Media,
    Appearance,
    Content,
    Ai,
    Notifications,
    Downloads,
    Privacy,
}

#[derive(Props, Clone, PartialEq)]
pub struct SettingsShellProps {
    pub active_category: SettingsCategoryPort,
    pub page_title: String,
    #[props(default)]
    pub page_subtitle: Option<String>,
    #[props(default)]
    pub back_to: Option<NavigationTarget>,
    #[props(default)]
    pub header_right: Option<Element>,
    pub children: Element,
}

type SettingsShellRenderer = fn(SettingsShellProps) -> Element;

static SETTINGS_SHELL_RENDERER: LazyLock<Mutex<Option<SettingsShellRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_settings_shell_renderer(renderer: SettingsShellRenderer) {
    *SETTINGS_SHELL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn SettingsShell(props: SettingsShellProps) -> Element {
    let renderer = *SETTINGS_SHELL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! { {props.children} },
    }
}

// ─── ShopProductCard Port (for Live Stream Shop tab) ────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct ShopProductCardProps {
    pub product: nostrblue_core::utils::nips::nip99::Product,
}

type ShopProductCardRenderer = fn(ShopProductCardProps) -> Element;

static SHOP_PRODUCT_CARD_RENDERER: LazyLock<Mutex<Option<ShopProductCardRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_shop_product_card_renderer(renderer: ShopProductCardRenderer) {
    *SHOP_PRODUCT_CARD_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn ShopProductCard(props: ShopProductCardProps) -> Element {
    let renderer = *SHOP_PRODUCT_CARD_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── LiveStreamRecipePanel Port ─────────────────────────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct LiveStreamRecipePanelProps {
    pub coord: String,
}

type LiveStreamRecipePanelRenderer = fn(LiveStreamRecipePanelProps) -> Element;

static LIVE_STREAM_RECIPE_PANEL_RENDERER: LazyLock<Mutex<Option<LiveStreamRecipePanelRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_live_stream_recipe_panel_renderer(renderer: LiveStreamRecipePanelRenderer) {
    *LIVE_STREAM_RECIPE_PANEL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn LiveStreamRecipePanel(props: LiveStreamRecipePanelProps) -> Element {
    let renderer = *LIVE_STREAM_RECIPE_PANEL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── PollCard Port (for NIP-29 Group inline polls) ──────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct PollCardProps {
    pub event: nostr::event::Event,
}

type PollCardRenderer = fn(PollCardProps) -> Element;

static POLL_CARD_RENDERER: LazyLock<Mutex<Option<PollCardRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_poll_card_renderer(renderer: PollCardRenderer) {
    *POLL_CARD_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn PollCard(props: PollCardProps) -> Element {
    let renderer = *POLL_CARD_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── GifPicker Port (for ComposerBody) ──────────────────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct GifPickerProps {
    pub on_gif_selected: EventHandler<String>,
    #[props(default = false)]
    pub icon_only: bool,
    #[props(default = "Add GIF".to_string())]
    pub aria_label: String,
    #[props(default = false)]
    pub disabled: bool,
}

type GifPickerRenderer = fn(GifPickerProps) -> Element;

static GIF_PICKER_RENDERER: LazyLock<Mutex<Option<GifPickerRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_gif_picker_renderer(renderer: GifPickerRenderer) {
    *GIF_PICKER_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn GifPicker(props: GifPickerProps) -> Element {
    let renderer = *GIF_PICKER_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── PollCreatorModal Port (for ComposerBody) ───────────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct PollCreatorModalProps {
    pub show: Signal<bool>,
    pub on_poll_created: EventHandler<String>,
}

type PollCreatorModalRenderer = fn(PollCreatorModalProps) -> Element;

static POLL_CREATOR_MODAL_RENDERER: LazyLock<Mutex<Option<PollCreatorModalRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_poll_creator_modal_renderer(renderer: PollCreatorModalRenderer) {
    *POLL_CREATOR_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn PollCreatorModal(props: PollCreatorModalProps) -> Element {
    let renderer = *POLL_CREATOR_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── DinnerPartyMenuSection Port (for CalendarEventViewer) ──────────────

#[derive(Props, Clone, PartialEq)]
pub struct DinnerPartyMenuSectionProps {
    pub event_coordinate: String,
    pub event_author: String,
    pub event_kind: u16,
    pub event_d_tag: String,
}

type DinnerPartyMenuSectionRenderer = fn(DinnerPartyMenuSectionProps) -> Element;

static DINNER_PARTY_MENU_SECTION_RENDERER: LazyLock<Mutex<Option<DinnerPartyMenuSectionRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_dinner_party_menu_section_renderer(renderer: DinnerPartyMenuSectionRenderer) {
    *DINNER_PARTY_MENU_SECTION_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn DinnerPartyMenuSection(props: DinnerPartyMenuSectionProps) -> Element {
    let renderer = *DINNER_PARTY_MENU_SECTION_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── CashuSendLightningModal Port (for Places contributions) ────────────

#[derive(Props, Clone, PartialEq)]
pub struct CashuSendLightningModalProps {
    pub initial_invoice: String,
    pub on_close: EventHandler<()>,
}

type CashuSendLightningModalRenderer = fn(CashuSendLightningModalProps) -> Element;

static CASHU_SEND_LIGHTNING_MODAL_RENDERER: LazyLock<
    Mutex<Option<CashuSendLightningModalRenderer>>,
> = LazyLock::new(|| Mutex::new(None));

pub fn register_cashu_send_lightning_modal_renderer(renderer: CashuSendLightningModalRenderer) {
    *CASHU_SEND_LIGHTNING_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn CashuSendLightningModal(props: CashuSendLightningModalProps) -> Element {
    let renderer = *CASHU_SEND_LIGHTNING_MODAL_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── WeatherRadarControls Port (for `/maps` Radar Layer) ────────────────

#[derive(Props, Clone, PartialEq)]
pub struct WeatherRadarControlsProps {
    pub handle: nostrblue_platform::map::MapHandle,
    pub center: nostrblue_protocol::places::Point,
    pub server: String,
}

type WeatherRadarControlsRenderer = fn(WeatherRadarControlsProps) -> Element;

static WEATHER_RADAR_CONTROLS_RENDERER: LazyLock<Mutex<Option<WeatherRadarControlsRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_weather_radar_controls_renderer(renderer: WeatherRadarControlsRenderer) {
    *WEATHER_RADAR_CONTROLS_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn WeatherRadarControls(props: WeatherRadarControlsProps) -> Element {
    let renderer = *WEATHER_RADAR_CONTROLS_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── EntityRatingSummary & EntityRatingsList Ports ──────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct EntityRatingSummaryProps {
    pub mark: nostrblue_protocol::ratings::RatingMark,
    pub target: String,
    #[props(default)]
    pub target_title: Option<String>,
    #[props(default)]
    pub target_event_id: Option<String>,
    #[props(default)]
    pub target_kind: Option<u16>,
    #[props(default)]
    pub target_author_pubkey: Option<String>,
    #[props(default = false)]
    pub compact: bool,
}

type EntityRatingSummaryRenderer = fn(EntityRatingSummaryProps) -> Element;

static ENTITY_RATING_SUMMARY_RENDERER: LazyLock<Mutex<Option<EntityRatingSummaryRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_entity_rating_summary_renderer(renderer: EntityRatingSummaryRenderer) {
    *ENTITY_RATING_SUMMARY_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn EntityRatingSummary(props: EntityRatingSummaryProps) -> Element {
    let renderer = *ENTITY_RATING_SUMMARY_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct EntityRatingsListProps {
    pub mark: nostrblue_protocol::ratings::RatingMark,
    pub target: String,
}

type EntityRatingsListRenderer = fn(EntityRatingsListProps) -> Element;

static ENTITY_RATINGS_LIST_RENDERER: LazyLock<Mutex<Option<EntityRatingsListRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_entity_ratings_list_renderer(renderer: EntityRatingsListRenderer) {
    *ENTITY_RATINGS_LIST_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn EntityRatingsList(props: EntityRatingsListProps) -> Element {
    let renderer = *ENTITY_RATINGS_LIST_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}

// ─── NoteCard Port (for Event Recap Tabs) ───────────────────────────────

#[derive(Props, Clone, PartialEq)]
pub struct NoteCardProps {
    pub event: nostr::event::Event,
    #[props(default = true)]
    pub collapsible: bool,
}

type NoteCardRenderer = fn(NoteCardProps) -> Element;

static NOTE_CARD_RENDERER: LazyLock<Mutex<Option<NoteCardRenderer>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_note_card_renderer(renderer: NoteCardRenderer) {
    *NOTE_CARD_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(renderer);
}

#[component]
pub fn NoteCard(props: NoteCardProps) -> Element {
    let renderer = *NOTE_CARD_RENDERER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match renderer {
        Some(f) => f(props),
        None => rsx! {},
    }
}
