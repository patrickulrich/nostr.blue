//! Pin Boards Store
//! Implements the Pinboards NIP with two-event architecture:
//! - Kind 30067: Pinboard Set (board metadata only)
//! - Kind 39067: Pin (individual content references)
//!
//! ## Submodules
//! - `fetch`: All async fetch, subscribe, and query functions
//! - `publish`: All publish, create, update, delete functions
#![allow(dead_code)]
#![allow(unused_imports)]
mod fetch;
mod publish;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client;
use crate::utils::event::{all_tag_values, first_tag_value};
use crate::utils::nip73::ExternalContentId;
use dioxus::prelude::*;
pub use fetch::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr::event::FinalizeEvent;
use nostr_sdk::prelude::*;
pub use nostrblue_protocol::pinboards::{
    canonicalize_coordinate, coordinate_kind, default_domain_for_content_type,
    derive_moodboard_palette, detect_board_domain, infer_content_type_for_kind,
    is_cyclic_board_pin, is_playable_pin_kind, parse_board_attachments, parse_board_kind_hints,
    parse_pin_geo_hint, preset_for, remove_board_from_addresses, section_label_for_tag,
    union_board_addresses, BoardAttachment, BoardDomainId, BoardDomainPreset,
    BoardPresentationMode, PinContentType, PinGeoHint, BOARD_DOMAIN_PRESETS, KIND_PIN,
    KIND_PINBOARD,
};
pub use publish::*;
use serde::{Deserialize, Serialize};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
const PINBOARD_CACHE_SIZE: usize = 100;
const PIN_CACHE_SIZE: usize = 500;
/// Pinboard (Kind 30067) - Board metadata only, no pins embedded
#[derive(Clone, Debug, PartialEq)]
pub struct Pinboard {
    pub d_tag: String,
    pub event_id: String,
    pub pubkey: String,
    pub naddr: String,
    pub a_tag: String,
    pub created_at: u64,
    pub title: String,
    pub description: Option<String>,
    pub image: Option<String>,
    pub tags: Vec<String>,
    /// Optional content-kind affinity hints (`k` tags, NBIP-01 v1.1).
    pub kind_hints: Vec<u16>,
    /// Optional companion `a` attachments (`soundtrack`, `event`, NBIP-01 v1.1).
    pub attachments: Vec<BoardAttachment>,
    /// If true, anyone can pin to this board and all pins are shown
    /// If false (default), only the owner's pins are displayed
    pub collaborative: bool,
    pub is_owner: bool,
    pub event: NostrEvent,
}
impl Pinboard {
    /// Get display title (falls back to d_tag if no title)
    pub fn display_title(&self) -> &str {
        if self.title.is_empty() {
            &self.d_tag
        } else {
            &self.title
        }
    }

    /// Detect the registered Design Guide §15 domain preset for this board.
    pub fn domain_id(&self) -> BoardDomainId {
        detect_board_domain(&self.tags, &self.kind_hints)
    }

    /// Optional attached soundtrack coordinate (`34139:...` playlist or `31237:...` radio).
    pub fn soundtrack_coordinate(&self) -> Option<&str> {
        self.attachments.iter().find_map(|a| match a {
            BoardAttachment::Soundtrack { coordinate, .. } => Some(coordinate.as_str()),
            _ => None,
        })
    }

    /// Optional attached calendar event coordinate (`31922:...` / `31923:...`).
    pub fn linked_event_coordinate(&self) -> Option<&str> {
        self.attachments.iter().find_map(|a| match a {
            BoardAttachment::Event { coordinate, .. } => Some(coordinate.as_str()),
            _ => None,
        })
    }
}
/// Pin reference - what content is being pinned
#[derive(Clone, Debug, PartialEq)]
pub enum PinReference {
    /// Reference to a Nostr event by ID (e tag)
    Event {
        id: String,
        relay_hint: Option<String>,
    },
    /// Reference to a parameterized replaceable event (a tag with non-30067 kind)
    Coordinate {
        address: String,
        relay_hint: Option<String>,
    },
    /// Reference to external content via NIP-73 (i tag + k tag)
    External {
        content: ExternalContentId,
        hint: Option<String>,
    },
}
impl PinReference {
    /// Derive the pin `d` tag value per the Pinboards spec: the referenced
    /// content's identifier (`e` -> event id, `a` -> coordinate string,
    /// `i`/NIP-73 -> external content id).
    pub fn d_tag_value(&self) -> String {
        match self {
            PinReference::Event { id, .. } => id.clone(),
            PinReference::Coordinate { address, .. } => {
                canonicalize_coordinate(address).unwrap_or_else(|| address.clone())
            }
            PinReference::External { content, .. } => content.to_string(),
        }
    }
    /// Infer content type from the reference
    pub fn infer_content_type(&self) -> PinContentType {
        match self {
            PinReference::External { content, .. } => match content {
                ExternalContentId::Url(url) => {
                    let lower = url.as_str().to_lowercase();
                    if is_image_url(&lower) {
                        PinContentType::Image
                    } else if is_video_url(&lower) {
                        PinContentType::Video
                    } else {
                        PinContentType::Link
                    }
                }
                ExternalContentId::Book(_) => PinContentType::Book,
                ExternalContentId::PodcastFeed(_)
                | ExternalContentId::PodcastEpisode(_)
                | ExternalContentId::PodcastPublisher(_) => PinContentType::Podcast,
                ExternalContentId::Movie(_) => PinContentType::Video,
                ExternalContentId::Paper(_) => PinContentType::Article,
                ExternalContentId::Geohash(_) => PinContentType::Location,
                ExternalContentId::Hashtag(_) => PinContentType::Text,
                ExternalContentId::BlockchainTransaction { .. }
                | ExternalContentId::BlockchainAddress { .. } => PinContentType::Link,
            },
            PinReference::Event { .. } => PinContentType::Note,
            PinReference::Coordinate { address, .. } => {
                if let Some(kind) = coordinate_kind(address) {
                    return infer_content_type_for_kind(kind, &[]);
                }
                PinContentType::Note
            }
        }
    }
    /// Get the display reference (URL or identifier)
    pub fn display_ref(&self) -> String {
        match self {
            PinReference::External { content, .. } => content.to_string(),
            PinReference::Event { id, .. } => id.clone(),
            PinReference::Coordinate { address, .. } => address.clone(),
        }
    }
}
/// Pin (Kind 39067) - Individual content reference
#[derive(Clone, Debug, PartialEq)]
pub struct Pin {
    pub event_id: String,
    pub pubkey: String,
    pub created_at: u64,
    /// The pin's `d` tag (derived from the referenced content per the spec).
    /// Empty for legacy pins published before the d-tag requirement.
    pub d_tag: String,
    pub board_addresses: Vec<String>,
    pub reference: PinReference,
    pub title: Option<String>,
    pub image: Option<String>,
    pub geo: Option<PinGeoHint>,
    pub content: String,
    pub tags: Vec<String>,
    pub event: NostrEvent,
}
impl Pin {
    /// Get inferred content type from reference
    /// Note: For Kind 30023 events, this returns Article. Use fetch_pin_content_type()
    /// to get accurate type by checking the actual referenced event's tags.
    pub fn content_type(&self) -> PinContentType {
        self.reference.infer_content_type()
    }
    /// Check if this is an unboarded pin (Pin Inbox — zero A tags).
    pub fn is_profile_pin(&self) -> bool {
        self.board_addresses.is_empty()
    }
    /// Whether this pin points to playable audio/video media.
    pub fn is_playable(&self) -> bool {
        if self.content_type().is_playable() {
            return true;
        }
        if let PinReference::Coordinate { address, .. } = &self.reference {
            return coordinate_kind(address).is_some_and(is_playable_pin_kind);
        }
        false
    }
    /// Human-readable section labels derived from this pin's `t` tags (`day-1`, `food`, etc.).
    pub fn section_labels(&self) -> Vec<String> {
        self.tags
            .iter()
            .filter_map(|t| section_label_for_tag(t))
            .collect()
    }
    /// Get display title (falls back to content type name)
    pub fn display_title(&self) -> String {
        self.title
            .clone()
            .unwrap_or_else(|| self.content_type().display_name().to_string())
    }
}
/// Combined view for rendering a board with its pins
#[derive(Clone, Debug, PartialEq)]
pub struct PinboardWithPins {
    pub board: Pinboard,
    pub pins: Vec<Pin>,
}
impl PinboardWithPins {
    /// Get pin count
    pub fn pin_count(&self) -> usize {
        self.pins.len()
    }
    /// Check if board is empty
    pub fn is_empty(&self) -> bool {
        self.pins.is_empty()
    }
}
/// Input data for creating/updating a pinboard
#[derive(Clone, Debug, Default)]
pub struct PinboardInput {
    pub title: String,
    pub description: Option<String>,
    pub image: Option<String>,
    pub tags: Vec<String>,
    /// Optional content-kind affinity hints (`k` tags).
    pub kind_hints: Vec<u16>,
    /// Optional companion `a` attachments (`soundtrack`, `event`).
    pub attachments: Vec<BoardAttachment>,
    /// If true, anyone can pin to this board and all pins are shown
    pub collaborative: bool,
}
/// Input data for creating a pin
#[derive(Clone, Debug)]
pub struct PinInput {
    pub board_addresses: Vec<String>,
    /// Whether `board_addresses` should be UNIONED with the existing pin's
    /// boards (additive intent — "also add to this board", used by selector
    /// modals that only know their own selection). When `false`, the caller
    /// provides the authoritative full board set (the pin form), so
    /// deselected boards are actually removed. Without this flag the
    /// unconditional union made un-pinning from a board impossible.
    pub merge_boards: bool,
    pub reference: PinReference,
    pub title: Option<String>,
    pub image: Option<String>,
    /// Optional geographic coordinates (`location` + `g` tags for Trip Boards).
    pub geo: Option<PinGeoHint>,
    pub content: String,
    pub tags: Vec<String>,
}
/// Metadata extracted from the referenced event for display in pin cards
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PinMetadata {
    /// Accurate content type (resolves Article vs Recipe for Kind 30023)
    pub content_type: Option<PinContentType>,
    /// Title from the referenced event
    pub title: Option<String>,
    /// Cover image URL from the referenced event
    pub image: Option<String>,
    /// Summary/description from the referenced event
    pub summary: Option<String>,
}
/// Represents a reaction on a pinboard or pin
#[derive(Clone, Debug)]
pub struct BoardReaction {
    pub event_id: String,
    pub pubkey: String,
    pub content: String,
    pub created_at: u64,
}
/// Represents a zap receipt
#[derive(Clone, Debug)]
pub struct BoardZap {
    pub event_id: String,
    pub sender_pubkey: Option<String>,
    pub amount_msats: u64,
    pub comment: Option<String>,
    pub created_at: u64,
}
/// Alias for backwards compatibility during migration
pub type PinBoard = Pinboard;
pub type PinBoardInput = PinboardInput;
pub type PinBoardContentType = PinContentType;
/// Pinboards cache (keyed by a_tag)
pub static PINBOARDS_CACHE: LazyLock<Mutex<LruCache<String, Pinboard>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(PINBOARD_CACHE_SIZE).unwrap())));
/// Pins cache (keyed by event_id)
pub static PINS_CACHE: LazyLock<Mutex<LruCache<String, Pin>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(PIN_CACHE_SIZE).unwrap())));
/// Loading state
pub static LOADING_PINBOARDS: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Store initialization state
pub static PINBOARDS_INITIALIZED: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// O(1) reactive lookup of the signed-in user's pinned targets (`d_tag -> board a_tags`).
/// A present key with an empty `Vec` represents an unboarded Pin Inbox item.
pub static USER_PINS_BY_TARGET: GlobalEntityStore<String, Vec<String>> =
    Global::new(|| EntityMap::new(1000));
/// Whether `USER_PINS_BY_TARGET` has been hydrated for the current session.
pub static USER_PINS_HYDRATED: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Single-flight in-flight guard preventing concurrent `PinSaveButton` mounts
/// from issuing duplicate `fetch_my_pins()` network requests.
pub(crate) static USER_PINS_HYDRATING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Record or update a signed-in user's pin membership in the O(1) reactive store.
pub fn record_user_pin(d_tag: String, board_addresses: Vec<String>) {
    if !d_tag.is_empty() && dioxus_core::Runtime::try_current().is_some() {
        USER_PINS_BY_TARGET
            .resolve()
            .insert_entry(d_tag, board_addresses);
    }
}

/// Remove a pin target from the signed-in user's O(1) reactive store (global delete).
pub fn remove_user_pin_from_registry(d_tag: &str) {
    if !d_tag.is_empty() && dioxus_core::Runtime::try_current().is_some() {
        USER_PINS_BY_TARGET.resolve().remove_entry(d_tag);
    }
}

/// Reactive O(1) check: whether the signed-in user currently has `d_tag` pinned (on any board or Pin Inbox).
pub fn is_target_pinned_reactive(d_tag: &str) -> bool {
    USER_PINS_BY_TARGET.resolve().get_tracked(d_tag).is_some()
}

/// Reactive O(1) lookup of the signed-in user's board coordinates containing `d_tag`.
pub fn boards_for_target_reactive(d_tag: &str) -> Vec<String> {
    USER_PINS_BY_TARGET
        .resolve()
        .get_tracked(d_tag)
        .unwrap_or_default()
}
/// Get a pinboard from cache by a_tag
pub fn get_cached_pinboard(a_tag: &str) -> Option<Pinboard> {
    PINBOARDS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(a_tag)
        .cloned()
}
/// Get a pinboard from cache by naddr
pub fn get_cached_pinboard_by_naddr(naddr: &str) -> Option<Pinboard> {
    let cache = PINBOARDS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .find(|(_, board)| board.naddr == naddr)
        .map(|(_, board)| board.clone())
}
/// Cache a pinboard
pub fn cache_pinboard(board: Pinboard) {
    PINBOARDS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(board.a_tag.clone(), board);
}
/// Cache multiple pinboards
pub fn cache_pinboards(boards: &[Pinboard]) {
    let mut cache = PINBOARDS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for board in boards {
        cache.put(board.a_tag.clone(), board.clone());
    }
}
/// Get all cached pinboards
pub fn get_all_cached_pinboards() -> Vec<Pinboard> {
    let cache = PINBOARDS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache.iter().map(|(_, board)| board.clone()).collect()
}
/// Get cached boards by author
pub fn get_cached_pinboards_by_author(pubkey: &str) -> Vec<Pinboard> {
    let cache = PINBOARDS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .filter(|(_, board)| board.pubkey == pubkey)
        .map(|(_, board)| board.clone())
        .collect()
}
/// Cache a pin
pub fn cache_pin(pin: Pin) {
    PINS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(pin.event_id.clone(), pin);
}
/// Cache multiple pins
pub fn cache_pins(pins: &[Pin]) {
    let mut cache = PINS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for pin in pins {
        cache.put(pin.event_id.clone(), pin.clone());
    }
}
/// Get cached pins for a board
pub fn get_cached_pins_for_board(board_a_tag: &str) -> Vec<Pin> {
    let cache = PINS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .filter(|(_, pin)| pin.board_addresses.contains(&board_a_tag.to_string()))
        .map(|(_, pin)| pin.clone())
        .collect()
}
/// Clear all caches
pub fn clear_cache() {
    PINBOARDS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    PINS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    USER_PINS_HYDRATING.store(false, std::sync::atomic::Ordering::Release);
    if dioxus_core::Runtime::try_current().is_some() {
        *PINBOARDS_INITIALIZED.write() = false;
        *USER_PINS_HYDRATED.write() = false;
        USER_PINS_BY_TARGET.resolve().clear_entries();
    }
}
/// Remove a pinboard from cache
pub fn remove_pinboard_from_cache(a_tag: &str) {
    PINBOARDS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop(a_tag);
}
/// Remove a pin from cache
pub fn remove_pin_from_cache(event_id: &str) {
    PINS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop(event_id);
}
/// Alias for old cache function
pub fn get_cached_board(a_tag: &str) -> Option<Pinboard> {
    get_cached_pinboard(a_tag)
}
/// Check if URL is an image (delegates to shared protocol extension check).
fn is_image_url(url: &str) -> bool {
    nostrblue_protocol::parsing::content_parser::is_image_url(url)
}
/// Check if URL is a video
fn is_video_url(url: &str) -> bool {
    let extensions = [
        ".mp4", ".m4v", ".webm", ".mov", ".avi", ".mkv", ".ogg", ".ogv", ".3gp", ".3gpp", ".flv",
    ];
    extensions.iter().any(|ext| url.ends_with(ext))
        || url.contains("youtube.com")
        || url.contains("youtu.be")
        || url.contains("vimeo.com")
}
/// Parse a pinboard event (Kind 30067)
pub fn parse_pinboard_event(
    event: &NostrEvent,
    current_user_pubkey: Option<&str>,
) -> Option<Pinboard> {
    if event.kind.as_u16() != KIND_PINBOARD {
        return None;
    }
    // NIP-33/NIP-01: a missing d tag is treated as d="" (empty coordinate),
    // not an invalid event.
    let d_tag = event
        .tags
        .iter()
        .find(|t| t.kind() == "d")
        .and_then(|t| t.content())
        .map(|s| s.to_string())
        .unwrap_or_default();
    let a_tag = format!("{}:{}:{}", KIND_PINBOARD, event.pubkey.to_hex(), d_tag);
    let naddr = match Coordinate::new(Kind::Custom(KIND_PINBOARD), event.pubkey)
        .identifier(&d_tag)
        .to_bech32()
    {
        Ok(n) => n,
        Err(e) => {
            log::error!("Failed to build naddr: {}", e);
            return None;
        }
    };
    let title = first_tag_value(&event.tags, "title").unwrap_or_else(|| d_tag.clone());
    let description = first_tag_value(&event.tags, "description");
    let image = first_tag_value(&event.tags, "image");
    let tags = all_tag_values(&event.tags, "t");
    let kind_hints = parse_board_kind_hints(event);
    let attachments = parse_board_attachments(event);
    let collaborative = event
        .tags
        .iter()
        .any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("collaborative"));
    let pubkey_hex = event.pubkey.to_hex();
    let is_owner = current_user_pubkey.is_some_and(|p| p == pubkey_hex);
    Some(Pinboard {
        d_tag,
        event_id: event.id.to_hex(),
        pubkey: pubkey_hex,
        naddr,
        a_tag,
        created_at: event.created_at.as_secs(),
        title,
        description,
        image,
        tags,
        kind_hints,
        attachments,
        collaborative,
        is_owner,
        event: event.clone(),
    })
}
/// Parse a pin event (Kind 39067)
pub fn parse_pin_event(event: &NostrEvent) -> Option<Pin> {
    if event.kind.as_u16() != KIND_PIN {
        return None;
    }
    let mut board_addresses: Vec<String> = Vec::new();
    let mut content_coordinate: Option<(String, Option<String>)> = None;
    let mut event_ref: Option<(String, Option<String>)> = None;
    let mut external_content: Option<(ExternalContentId, Option<String>)> = None;
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        match slice.first().map(|s| s.as_str()) {
            Some("A") => {
                if let Some(address) = slice.get(1) {
                    if address.starts_with("30067:") {
                        board_addresses.push(address.to_string());
                    } else if address.starts_with("naddr1")
                        && let Ok(coord) = Coordinate::from_bech32(address)
                            && coord.kind.as_u16() == KIND_PINBOARD {
                                let a_tag = format!(
                                    "{}:{}:{}",
                                    coord.kind.as_u16(),
                                    coord.public_key.to_hex(),
                                    coord.identifier,
                                );
                                board_addresses.push(a_tag);
                            }
                }
            }
            Some("a") => {
                if let Some(address) = slice.get(1) {
                    let relay_hint = slice.get(2).map(|s| s.to_string());
                    content_coordinate = Some((address.to_string(), relay_hint));
                }
            }
            Some("e") => {
                if let Some(id) = slice.get(1) {
                    let relay_hint = slice.get(2).map(|s| s.to_string());
                    event_ref = Some((id.to_string(), relay_hint));
                }
            }
            _ => {}
        }
        if let Ok(Nip73Tag::ExternalContent { content, hint }) = Nip73Tag::try_from(tag) {
            external_content = Some((content.clone(), hint.as_ref().map(|u| u.to_string())));
        }
    }
    let reference = if let Some((id, relay_hint)) = event_ref {
        PinReference::Event { id, relay_hint }
    } else if let Some((address, relay_hint)) = content_coordinate {
        PinReference::Coordinate {
            address,
            relay_hint,
        }
    } else if let Some((content, hint)) = external_content {
        PinReference::External { content, hint }
    } else {
        log::warn!("Pin event {} has no content reference", event.id.to_hex());
        return None;
    };
    let title = first_tag_value(&event.tags, "title");
    let image = first_tag_value(&event.tags, "image");
    let geo = parse_pin_geo_hint(event);
    let tags = all_tag_values(&event.tags, "t");
    // Spec requires a d tag on pins; tolerate legacy pins without one.
    let d_tag = event
        .tags
        .iter()
        .find(|t| t.kind() == "d")
        .and_then(|t| t.content())
        .map(|s| s.to_string())
        .unwrap_or_default();
    Some(Pin {
        event_id: event.id.to_hex(),
        pubkey: event.pubkey.to_hex(),
        created_at: event.created_at.as_secs(),
        d_tag,
        board_addresses,
        reference,
        title,
        image,
        geo,
        content: event.content.clone(),
        tags,
        event: event.clone(),
    })
}
/// Extract metadata from an event based on its kind
pub(crate) fn extract_event_metadata(event: &NostrEvent, kind: u16) -> PinMetadata {
    let tags = &event.tags;
    let title = first_tag_value(tags, "title");
    let image = first_tag_value(tags, "image");
    let summary = first_tag_value(tags, "summary");
    let hashtags: Vec<String> = tags.hashtags().map(str::to_string).collect();
    let inferred = infer_content_type_for_kind(kind, &hashtags);
    let content_type = if matches!(
        kind,
        0 | 1
            | 11
            | 20
            | 21
            | 22
            | 54
            | 1111
            | 1337
            | 30009
            | 30023
            | 30040
            | 30041
            | 30054
            | 30067
            | 30311
            | 30312
            | 30313
            | 30402
            | 30405
            | 30617
            | 30817
            | 30818
            | 31237
            | 31337
            | 31871
            | 31872
            | 31922
            | 31923
            | 31924
            | 32267
            | 34139
            | 34235
            | 34236
            | 34259
            | 34550
            | 36787
            | 37515
            | 39701
    ) {
        Some(inferred)
    } else {
        None
    };
    PinMetadata {
        content_type,
        title,
        image,
        summary,
    }
}
/// Build a filter for fetching pinboards
pub fn pinboards_filter(limit: usize) -> Filter {
    Filter::new().kind(Kind::Custom(KIND_PINBOARD)).limit(limit)
}
/// Build a filter for a specific pinboard by coordinate
pub fn pinboard_by_coord_filter(pubkey: PublicKey, identifier: &str) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_PINBOARD))
        .author(pubkey)
        .identifier(identifier)
}
/// Build a filter for pinboards by author
pub fn pinboards_by_author_filter(pubkey: PublicKey, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_PINBOARD))
        .author(pubkey)
        .limit(limit)
}
/// Build a filter for pinboards with pagination
pub fn pinboards_paginated_filter(limit: usize, until: Option<u64>) -> Filter {
    let mut filter = Filter::new().kind(Kind::Custom(KIND_PINBOARD)).limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    filter
}
/// Build a filter for pinboards by hashtag
pub fn pinboards_by_hashtag_filter(hashtag: &str, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_PINBOARD))
        .hashtag(hashtag)
        .limit(limit)
}
/// Build a filter for pins referencing a board (uppercase A per NIP spec)
pub fn pins_for_board_filter(board_a_tag: &str, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_PIN))
        .custom_tag(SingleLetterTag::from_char('A').unwrap(), board_a_tag)
        .limit(limit)
}
/// Build a filter for pins by author
pub fn pins_by_author_filter(pubkey: PublicKey, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_PIN))
        .author(pubkey)
        .limit(limit)
}
/// Build a filter for pins by author referencing a specific board (uppercase A per NIP spec)
pub fn pins_by_author_for_board_filter(
    pubkey: PublicKey,
    board_a_tag: &str,
    limit: usize,
) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_PIN))
        .author(pubkey)
        .custom_tag(SingleLetterTag::from_char('A').unwrap(), board_a_tag)
        .limit(limit)
}
/// Build a filter for reactions on a pinboard
pub fn pinboard_reactions_filter(a_tag: &str, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Reaction)
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), a_tag)
        .limit(limit)
}
/// Build a filter for zaps on a pinboard
pub fn pinboard_zaps_filter(a_tag: &str, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::ZapReceipt)
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), a_tag)
        .limit(limit)
}
/// Build a filter for reactions on a pin
pub fn pin_reactions_filter(event_id: &str, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Reaction)
        .custom_tag(SingleLetterTag::from_char('e').unwrap(), event_id)
        .limit(limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_keys() -> Keys {
        Keys::generate()
    }

    fn hex_id(seed: char) -> String {
        std::iter::repeat_n(seed, 64).collect()
    }

    #[test]
    fn test_d_tag_value_event_ref() {
        let id = hex_id('a');
        let reference = PinReference::Event {
            id: id.clone(),
            relay_hint: None,
        };
        assert_eq!(reference.d_tag_value(), id);
    }

    #[test]
    fn test_d_tag_value_coordinate_ref_normalizes_naddr() {
        let keys = test_keys();
        let coord =
            Coordinate::new(Kind::Custom(30023), keys.public_key()).identifier("tokyo-guide");
        let expected = format!("30023:{}:tokyo-guide", keys.public_key().to_hex());
        // Coordinate string form passes through normalized
        assert_eq!(
            PinReference::Coordinate {
                address: expected.clone(),
                relay_hint: None,
            }
            .d_tag_value(),
            expected
        );
        // naddr form normalizes to the same coordinate string
        let naddr = coord.to_bech32().unwrap();
        assert_eq!(
            PinReference::Coordinate {
                address: naddr,
                relay_hint: None,
            }
            .d_tag_value(),
            expected
        );
    }

    #[test]
    fn test_d_tag_value_external_ref() {
        let reference = PinReference::External {
            content: ExternalContentId::Book("9784805311981".to_string()),
            hint: None,
        };
        assert_eq!(reference.d_tag_value(), "isbn:9784805311981");
    }

    #[test]
    fn test_parse_pin_event_extracts_d_tag() {
        let id = hex_id('b');
        let board = format!("30067:{}:japan-trip", hex_id('c'));
        let event = EventBuilder::new(Kind::Custom(KIND_PIN), "Sunrise at Mt. Fuji")
            .tags(vec![
                Tag::identifier(&id),
                Tag::custom('A',
                    vec![board],
                ),
                Tag::custom('e',
                    vec![id.clone()],
                ),
            ])
            .finalize(&test_keys())
            .unwrap();
        let pin = parse_pin_event(&event).expect("pin should parse");
        assert_eq!(pin.d_tag, id);
        assert_eq!(pin.board_addresses.len(), 1);
    }

    #[test]
    fn test_parse_pin_event_tolerates_missing_d_tag() {
        // Legacy pins (published before the d-tag requirement) must keep parsing.
        let id = hex_id('d');
        let event = EventBuilder::new(Kind::Custom(KIND_PIN), "legacy pin")
            .tags(vec![Tag::custom('e',
                vec![id],
            )])
            .finalize(&test_keys())
            .unwrap();
        let pin = parse_pin_event(&event).expect("legacy pin should parse");
        assert_eq!(pin.d_tag, "");
    }

    #[test]
    fn test_parse_pinboard_event_missing_d_tag_is_empty_not_dropped() {
        // NIP-33/NIP-01: missing d is d="", not an invalid event.
        let event = EventBuilder::new(Kind::Custom(KIND_PINBOARD), "")
            .tags(vec![Tag::custom("title",
                vec!["Untitled Board"],
            )])
            .finalize(&test_keys())
            .unwrap();
        let board = parse_pinboard_event(&event, None).expect("board with d=\"\" should parse");
        assert_eq!(board.d_tag, "");
        assert_eq!(board.title, "Untitled Board");
    }

    #[test]
    fn test_coordinate_inference_39701_is_link() {
        let keys = test_keys();
        let address = format!("39701:{}:example.com/page", keys.public_key().to_hex());
        let reference = PinReference::Coordinate {
            address,
            relay_hint: None,
        };
        assert_eq!(reference.infer_content_type(), PinContentType::Link);
    }

    #[test]
    fn test_extract_event_metadata_media_kinds() {
        let event = EventBuilder::new(Kind::Custom(20), "")
            .tags(vec![Tag::custom("imeta",
                vec!["url https://example.com/f.jpg".to_string()],
            )])
            .finalize(&test_keys())
            .unwrap();
        assert_eq!(
            extract_event_metadata(&event, 20).content_type,
            Some(PinContentType::Image)
        );
        assert_eq!(
            extract_event_metadata(&event, 21).content_type,
            Some(PinContentType::Video)
        );
        assert_eq!(
            extract_event_metadata(&event, 22).content_type,
            Some(PinContentType::Video)
        );
        assert_eq!(
            extract_event_metadata(&event, 39701).content_type,
            Some(PinContentType::Link)
        );
        assert_eq!(
            extract_event_metadata(&event, 1).content_type,
            Some(PinContentType::Note)
        );
    }
}
