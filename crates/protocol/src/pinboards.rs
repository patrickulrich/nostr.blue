//! Pure-Rust NBIP-01 Pinboards protocol codec, domain preset registry, and helpers.
//!
//! Zero Dioxus, platform, or store dependencies. Implements NBIP-01 v1.1:
//! - Kind `30067`: Pinboard Set (addressable metadata, optional `k` affinity & `a` attachments)
//! - Kind `39067`: Pin (addressable content reference with canonical `d`/`a`/`A`, optional `g`/`location`)

use nostr::event::Event;
use nostr::nips::nip01::Coordinate;
use nostr::nips::nip19::FromBech32;
use serde::{Deserialize, Serialize};

/// Kind 30067 — Pinboard Set (addressable board metadata).
pub const KIND_PINBOARD: u16 = 30067;

/// Kind 39067 — Pin (addressable content reference).
pub const KIND_PIN: u16 = 39067;

/// High-level content classification for a pinned Nostr or external reference.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinContentType {
    Text,
    Link,
    Image,
    Video,
    Profile,
    Note,
    Recipe,
    Community,
    CodeRepo,
    Podcast,
    Music,
    CalendarEvent,
    Article,
    LiveStream,
    Badge,
    Pinboard,
    Book,
    Location,
    Product,
    Wiki,
    Publication,
    Topic,
    Attestation,
    Spec,
}

impl std::fmt::Display for PinContentType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::Text => "text",
            Self::Link => "link",
            Self::Image => "image",
            Self::Video => "video",
            Self::Profile => "profile",
            Self::Note => "note",
            Self::Recipe => "recipe",
            Self::Community => "community",
            Self::CodeRepo => "code_repo",
            Self::Podcast => "podcast",
            Self::Music => "music",
            Self::CalendarEvent => "calendar_event",
            Self::Article => "article",
            Self::LiveStream => "live_stream",
            Self::Badge => "badge",
            Self::Pinboard => "pinboard",
            Self::Book => "book",
            Self::Location => "location",
            Self::Product => "product",
            Self::Wiki => "wiki",
            Self::Publication => "publication",
            Self::Topic => "topic",
            Self::Attestation => "attestation",
            Self::Spec => "spec",
        };
        f.write_str(s)
    }
}

impl PinContentType {
    /// Human-readable display label for UI badges and menus.
    pub const fn display_name(&self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Link => "Link",
            Self::Image => "Image",
            Self::Video => "Video",
            Self::Profile => "Profile",
            Self::Note => "Note",
            Self::Recipe => "Recipe",
            Self::Community => "Community",
            Self::CodeRepo => "Code Repository",
            Self::Podcast => "Podcast",
            Self::Music => "Music",
            Self::CalendarEvent => "Calendar Event",
            Self::Article => "Article",
            Self::LiveStream => "Live Stream",
            Self::Badge => "Badge",
            Self::Pinboard => "Pinboard",
            Self::Book => "Book",
            Self::Location => "Place",
            Self::Product => "Product",
            Self::Wiki => "Wiki",
            Self::Publication => "Publication",
            Self::Topic => "Topic",
            Self::Attestation => "Attestation",
            Self::Spec => "Protocol Spec",
        }
    }

    /// Whether pins of this type represent playable audio/video media for Mixtape Boards.
    pub const fn is_playable(&self) -> bool {
        matches!(self, Self::Music | Self::Podcast | Self::Video | Self::LiveStream)
    }
}

/// Normalize a coordinate string or `naddr1…` into canonical `<kind>:<lowercase-64-hex>:<d-tag>`.
///
/// Returns `None` if `raw` cannot be parsed as a valid Nostr addressable coordinate.
pub fn canonicalize_coordinate(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let coord = if trimmed.starts_with("naddr1") {
        Coordinate::from_bech32(trimmed).ok()?
    } else {
        Coordinate::parse(trimmed).ok()?
    };
    Some(format!(
        "{}:{}:{}",
        coord.kind.as_u16(),
        coord.public_key.to_hex(),
        coord.identifier
    ))
}

/// Extract the numeric kind from a canonical coordinate or `naddr1…`.
pub fn coordinate_kind(raw: &str) -> Option<u16> {
    let trimmed = raw.trim();
    if trimmed.starts_with("naddr1") {
        Coordinate::from_bech32(trimmed).ok().map(|c| c.kind.as_u16())
    } else {
        trimmed.split(':').next()?.parse::<u16>().ok()
    }
}

/// Infer [`PinContentType`] from a Nostr event kind and optional hashtags.
///
/// Correctly disambiguates `kind 30023` Articles vs. Recipes (`#nostrcooking` / `#zapcooking`)
/// and removes the historical `30078 => Recipe` mis-mapping.
pub fn infer_content_type_for_kind(kind: u16, hashtags: &[String]) -> PinContentType {
    match kind {
        0 => PinContentType::Profile,
        1 => PinContentType::Note,
        11 | 1111 => PinContentType::Topic,
        20 => PinContentType::Image,
        21 | 22 | 34235 | 34236 => PinContentType::Video,
        54 | 30054 => PinContentType::Podcast,
        30009 => PinContentType::Badge,
        30023 => {
            if hashtags.iter().any(|t| {
                let lower = t.to_ascii_lowercase();
                lower == crate::recipes::recipe::RECIPE_TAG_PREFIX
                    || lower == crate::recipes::recipe::RECIPE_TAG_PREFIX_ALT
            }) {
                PinContentType::Recipe
            } else {
                PinContentType::Article
            }
        }
        30040 | 30041 => PinContentType::Publication,
        30067 => PinContentType::Pinboard,
        30311..=30313 => PinContentType::LiveStream,
        30402 | 30405 => PinContentType::Product,
        30617 | 1337 => PinContentType::CodeRepo,
        30817 => PinContentType::Spec,
        30818 => PinContentType::Wiki,
        31237 | 31337 | 32267 | 34139 | 36787 => PinContentType::Music,
        31871 | 31872 | 34259 => PinContentType::Attestation,
        31922..=31924 => PinContentType::CalendarEvent,
        34550 => PinContentType::Community,
        37515 => PinContentType::Location,
        39701 => PinContentType::Link,
        _ => PinContentType::Note,
    }
}

/// Whether a Nostr event kind is directly playable inside a Mixtape/Listening Pinboard.
pub const fn is_playable_pin_kind(kind: u16) -> bool {
    matches!(kind, 21 | 22 | 54 | 31237 | 31337 | 34139 | 34235 | 34236 | 36787)
}

/// Standardized Tier-3 / Domain Preset identifiers for NBIP-01 Pinboards (§15).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardDomainId {
    General,
    Cookbook,
    TripBoard,
    Moodboard,
    Mixtape,
    Wishlist,
    Reading,
}

/// Default visual presentation mode for `PinboardViewer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoardPresentationMode {
    Masonry,
    MapAndItinerary,
    FramelessMoodboard,
}

/// Registered metadata for a Pinboard domain preset (Design Guide §15B Tier 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoardDomainPreset {
    pub id: BoardDomainId,
    pub canonical_tag: &'static str,
    pub display_name: &'static str,
    pub plural_name: &'static str,
    pub save_cta: &'static str,
    pub kind_hint: Option<u16>,
    pub default_mode: BoardPresentationMode,
    pub section_presets: &'static [&'static str],
}

pub const BOARD_DOMAIN_PRESETS: &[BoardDomainPreset] = &[
    BoardDomainPreset {
        id: BoardDomainId::General,
        canonical_tag: "",
        display_name: "Pinboard",
        plural_name: "Pinboards",
        save_cta: "Pin to Board",
        kind_hint: None,
        default_mode: BoardPresentationMode::Masonry,
        section_presets: &[],
    },
    BoardDomainPreset {
        id: BoardDomainId::Cookbook,
        canonical_tag: "cookbook",
        display_name: "Cookbook",
        plural_name: "Cookbooks",
        save_cta: "Save to Cookbook",
        kind_hint: Some(30023),
        default_mode: BoardPresentationMode::Masonry,
        section_presets: &["breakfast", "mains", "sides", "desserts", "drinks", "baking"],
    },
    BoardDomainPreset {
        id: BoardDomainId::TripBoard,
        canonical_tag: "trip-board",
        display_name: "Trip Board",
        plural_name: "Trip Boards",
        save_cta: "Add to Trip Board",
        kind_hint: Some(37515),
        default_mode: BoardPresentationMode::MapAndItinerary,
        section_presets: &["day-1", "day-2", "day-3", "food", "stays", "sights"],
    },
    BoardDomainPreset {
        id: BoardDomainId::Moodboard,
        canonical_tag: "moodboard",
        display_name: "Moodboard",
        plural_name: "Moodboards",
        save_cta: "Save to Moodboard",
        kind_hint: Some(20),
        default_mode: BoardPresentationMode::FramelessMoodboard,
        section_presets: &["color", "texture", "architecture", "art", "inspiration"],
    },
    BoardDomainPreset {
        id: BoardDomainId::Mixtape,
        canonical_tag: "mixtape",
        display_name: "Mixtape Board",
        plural_name: "Mixtapes",
        save_cta: "Add to Mixtape",
        kind_hint: Some(36787),
        default_mode: BoardPresentationMode::Masonry,
        section_presets: &["chill", "focus", "upbeat", "late-night"],
    },
    BoardDomainPreset {
        id: BoardDomainId::Wishlist,
        canonical_tag: "wishlist",
        display_name: "Wishlist",
        plural_name: "Wishlists",
        save_cta: "Add to Wishlist",
        kind_hint: Some(30402),
        default_mode: BoardPresentationMode::Masonry,
        section_presets: &["gear", "gifts", "home", "tech"],
    },
    BoardDomainPreset {
        id: BoardDomainId::Reading,
        canonical_tag: "reading",
        display_name: "Reading List",
        plural_name: "Reading Lists",
        save_cta: "Save to Reading List",
        kind_hint: Some(30023),
        default_mode: BoardPresentationMode::Masonry,
        section_presets: &["to-read", "favorites", "reference"],
    },
];

/// Look up a preset specification by domain ID.
pub fn preset_for(id: BoardDomainId) -> &'static BoardDomainPreset {
    BOARD_DOMAIN_PRESETS
        .iter()
        .find(|p| p.id == id)
        .unwrap_or(&BOARD_DOMAIN_PRESETS[0])
}

/// Detect the most specific domain preset for a board given its `t` hashtags and optional `k` hints.
pub fn detect_board_domain(tags: &[String], kind_hints: &[u16]) -> BoardDomainId {
    for tag in tags {
        match tag.trim().to_ascii_lowercase().as_str() {
            "cookbook" | "cookbooks" | "recipes" => return BoardDomainId::Cookbook,
            "trip-board" | "trip" | "itinerary" | "place-guide" => return BoardDomainId::TripBoard,
            "moodboard" | "mood-board" | "aesthetic" => return BoardDomainId::Moodboard,
            "mixtape" | "listening" => return BoardDomainId::Mixtape,
            "wishlist" | "gear" => return BoardDomainId::Wishlist,
            "reading" | "reading-list" | "books" => return BoardDomainId::Reading,
            _ => {}
        }
    }
    for &k in kind_hints {
        match k {
            37515 => return BoardDomainId::TripBoard,
            30402 => return BoardDomainId::Wishlist,
            36787 | 31337 | 31237 => return BoardDomainId::Mixtape,
            20 => return BoardDomainId::Moodboard,
            _ => {}
        }
    }
    BoardDomainId::General
}

/// Suggest the default domain preset when pinning a given content type.
pub const fn default_domain_for_content_type(ct: &PinContentType) -> BoardDomainId {
    match ct {
        PinContentType::Recipe => BoardDomainId::Cookbook,
        PinContentType::Location => BoardDomainId::TripBoard,
        PinContentType::Image => BoardDomainId::Moodboard,
        PinContentType::Music | PinContentType::Podcast => BoardDomainId::Mixtape,
        PinContentType::Product => BoardDomainId::Wishlist,
        PinContentType::Article
        | PinContentType::Wiki
        | PinContentType::Publication
        | PinContentType::Book
        | PinContentType::Spec => BoardDomainId::Reading,
        _ => BoardDomainId::General,
    }
}

/// Optional geographic hint carried on a `kind 39067` pin (`location` and/or `g` tag).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PinGeoHint {
    pub lat: f64,
    pub lon: f64,
}

impl PinGeoHint {
    pub fn new(lat: f64, lon: f64) -> Option<Self> {
        ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon))
            .then_some(Self { lat, lon })
    }

    pub fn geohash(&self, precision: usize) -> Option<String> {
        crate::places::Point::new(self.lat, self.lon)?.hash(precision.clamp(1, 8))
    }
}

/// Extract a geographic point hint from a pin event's `location` or `g` tags.
pub fn parse_pin_geo_hint(event: &Event) -> Option<PinGeoHint> {
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(String::as_str) == Some("location")
            && s.len() >= 3
            && let (Ok(lat), Ok(lon)) = (s[1].parse::<f64>(), s[2].parse::<f64>())
            && let Some(pt) = PinGeoHint::new(lat, lon)
        {
            return Some(pt);
        }
    }
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(String::as_str) == Some("g")
            && let Some(hash) = s.get(1)
            && let Some(bounds) = crate::places::Bounds::decode(hash)
        {
            let c = bounds.center();
            return PinGeoHint::new(c.lat, c.lon);
        }
    }
    None
}

/// Optional companion attachments carried on a `kind 30067` board event (`a` tag with marker).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoardAttachment {
    Soundtrack { coordinate: String, relay_hint: Option<String> },
    Event { coordinate: String, relay_hint: Option<String> },
}

/// Parse optional `k` kind-affinity hints from a `kind 30067` board event.
pub fn parse_board_kind_hints(event: &Event) -> Vec<u16> {
    event
        .tags
        .iter()
        .filter_map(|t| {
            let s = t.as_slice();
            (s.first().map(String::as_str) == Some("k"))
                .then(|| s.get(1)?.parse::<u16>().ok())
                .flatten()
        })
        .collect()
}

/// Parse optional companion `a` attachments (`soundtrack`, `event`) from a `kind 30067` board event.
pub fn parse_board_attachments(event: &Event) -> Vec<BoardAttachment> {
    let mut out = Vec::new();
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(String::as_str) != Some("a") {
            continue;
        }
        let Some(raw_coord) = s.get(1) else { continue };
        let Some(coord) = canonicalize_coordinate(raw_coord) else { continue };
        let relay_hint = s.get(2).filter(|r| !r.is_empty()).cloned();
        let marker = s.get(3).map(|m| m.to_ascii_lowercase());
        match marker.as_deref() {
            Some("soundtrack") => out.push(BoardAttachment::Soundtrack {
                coordinate: coord,
                relay_hint,
            }),
            Some("event") => out.push(BoardAttachment::Event {
                coordinate: coord,
                relay_hint,
            }),
            _ => {}
        }
    }
    out
}

/// Union new board coordinates with existing ones (canonicalized, order-preserving, deduplicated).
pub fn union_board_addresses(new: Vec<String>, existing: Vec<String>) -> Vec<String> {
    let mut merged = Vec::with_capacity(new.len() + existing.len());
    for raw in new.into_iter().chain(existing) {
        let addr = canonicalize_coordinate(&raw).unwrap_or(raw);
        if !addr.is_empty() && !merged.contains(&addr) {
            merged.push(addr);
        }
    }
    merged
}

/// Remove a single board coordinate from an existing pin's board set (per-board unpin).
pub fn remove_board_from_addresses(existing: &[String], board_to_remove: &str) -> Vec<String> {
    let target = canonicalize_coordinate(board_to_remove)
        .unwrap_or_else(|| board_to_remove.trim().to_string());
    existing
        .iter()
        .filter_map(|raw| {
            let norm = canonicalize_coordinate(raw).unwrap_or_else(|| raw.trim().to_string());
            (!norm.is_empty() && norm != target).then_some(norm)
        })
        .collect()
}

/// Guard against cyclic nested board pins (a board pinning itself).
pub fn is_cyclic_board_pin(parent_board_a_tag: &str, child_board_a_tag: &str) -> bool {
    let parent = canonicalize_coordinate(parent_board_a_tag)
        .unwrap_or_else(|| parent_board_a_tag.trim().to_string());
    let child = canonicalize_coordinate(child_board_a_tag)
        .unwrap_or_else(|| child_board_a_tag.trim().to_string());
    !parent.is_empty() && parent == child
}

/// Extract clean human-readable section labels from a pin's `t` tags (e.g., `day-1` → `"Day 1"`).
pub fn section_label_for_tag(tag: &str) -> Option<String> {
    let lower = tag.trim().to_ascii_lowercase();
    if let Some(num) = lower.strip_prefix("day-")
        && !num.is_empty()
        && num.bytes().all(|b| b.is_ascii_digit())
    {
        return Some(format!("Day {num}"));
    }
    match lower.as_str() {
        "food" => Some("Food & Coffee".to_string()),
        "stays" => Some("Stays".to_string()),
        "sights" => Some("Sights".to_string()),
        "breakfast" => Some("Breakfast".to_string()),
        "mains" => Some("Mains".to_string()),
        "sides" => Some("Sides".to_string()),
        "desserts" => Some("Desserts".to_string()),
        "drinks" => Some("Drinks".to_string()),
        "baking" => Some("Baking".to_string()),
        "gear" => Some("Gear".to_string()),
        "gifts" => Some("Gifts".to_string()),
        "to-read" => Some("To Read".to_string()),
        "favorites" => Some("Favorites".to_string()),
        "reference" => Some("Reference".to_string()),
        _ => None,
    }
}

/// Deterministic 5-swatch ambient palette derived purely client-side from board identity + pin titles/URLs
/// (zero remote image CORS fetches required, always theme-harmonious for Moodboards).
pub fn derive_moodboard_palette(seed_strings: &[String]) -> [&'static str; 5] {
    const PALETTES: &[[&str; 5]] = &[
        ["#d97757", "#e8b48c", "#f3dec6", "#6b8f71", "#2f4858"],
        ["#3b5998", "#6d9dc5", "#a9d6e5", "#e29578", "#22333b"],
        ["#9b5de5", "#f15bb5", "#fee440", "#00bbf9", "#00f5d4"],
        ["#5f0f40", "#9a031e", "#fb8b24", "#e36414", "#0f4c5c"],
        ["#264653", "#2a9d8f", "#e9c46a", "#f4a261", "#e76f51"],
        ["#606c38", "#283618", "#fefae0", "#dda15e", "#bc6c25"],
        ["#4a4e69", "#9a8c98", "#c9ada7", "#f2e9e4", "#22223b"],
        ["#006d77", "#83c5be", "#edf6f9", "#ffddd2", "#e29578"],
    ];
    let mut hash: u64 = 0xcbf29ce484222325;
    for s in seed_strings {
        for b in s.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    PALETTES[(hash as usize) % PALETTES.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
    use nostr::key::Keys;
    use nostr::nips::nip19::ToBech32;

    #[test]
    fn canonicalizes_naddr_and_coordinate_identically() {
        let keys = Keys::generate();
        let pk = keys.public_key();
        let coord = Coordinate::new(Kind::Custom(30023), pk).identifier("sourdough");
        let expected = format!("30023:{}:sourdough", pk.to_hex());
        let naddr = coord.to_bech32().unwrap();
        assert_eq!(canonicalize_coordinate(&naddr).as_deref(), Some(expected.as_str()));
        assert_eq!(canonicalize_coordinate(&expected).as_deref(), Some(expected.as_str()));
        assert_eq!(canonicalize_coordinate("not-a-coord"), None);
    }

    #[test]
    fn kind_30078_is_not_recipe_and_30023_disambiguates() {
        assert_ne!(infer_content_type_for_kind(30078, &[]), PinContentType::Recipe);
        assert_eq!(infer_content_type_for_kind(30023, &[]), PinContentType::Article);
        assert_eq!(
            infer_content_type_for_kind(30023, &["zapcooking".to_string()]),
            PinContentType::Recipe
        );
        assert_eq!(
            infer_content_type_for_kind(30023, &["nostrcooking".to_string()]),
            PinContentType::Recipe
        );
        assert_eq!(infer_content_type_for_kind(37515, &[]), PinContentType::Location);
        assert_eq!(infer_content_type_for_kind(30402, &[]), PinContentType::Product);
        assert_eq!(infer_content_type_for_kind(36787, &[]), PinContentType::Music);
    }

    #[test]
    fn per_board_unpin_keeps_other_boards() {
        let keys = Keys::generate();
        let pk = keys.public_key().to_hex();
        let b1 = format!("30067:{pk}:board-a");
        let b2 = format!("30067:{pk}:board-b");
        let remaining = remove_board_from_addresses(&[b1.clone(), b2.clone()], &b1);
        assert_eq!(remaining, vec![b2]);
    }

    #[test]
    fn detects_domains_and_geo_hints_and_attachments() {
        assert_eq!(
            detect_board_domain(&["trip-board".to_string()], &[]),
            BoardDomainId::TripBoard
        );
        assert_eq!(
            detect_board_domain(&["moodboard".to_string()], &[]),
            BoardDomainId::Moodboard
        );
        assert_eq!(detect_board_domain(&[], &[37515]), BoardDomainId::TripBoard);

        let keys = Keys::generate();
        let pl = format!("34139:{}:kitchen-jazz", keys.public_key().to_hex());
        let board_ev = EventBuilder::new(Kind::Custom(KIND_PINBOARD), "")
            .tags(vec![
                Tag::identifier("sunday-cook"),
                Tag::custom("k", ["30023"]),
                Tag::custom("a", [pl.as_str(), "wss://relay.example", "soundtrack"]),
            ])
            .finalize(&keys)
            .unwrap();
        assert_eq!(parse_board_kind_hints(&board_ev), vec![30023]);
        assert_eq!(
            parse_board_attachments(&board_ev),
            vec![BoardAttachment::Soundtrack {
                coordinate: pl,
                relay_hint: Some("wss://relay.example".to_string()),
            }]
        );

        let pin_ev = EventBuilder::new(Kind::Custom(KIND_PIN), "Best espresso")
            .tags(vec![
                Tag::identifier("37515:abc:cafe"),
                Tag::custom("location", ["35.0067", "135.7644"]),
            ])
            .finalize(&keys)
            .unwrap();
        let geo = parse_pin_geo_hint(&pin_ev).expect("geo hint");
        assert!((geo.lat - 35.0067).abs() < 1e-6);
        assert!((geo.lon - 135.7644).abs() < 1e-6);
    }

    #[test]
    fn cyclic_board_detection_and_sections() {
        let keys = Keys::generate();
        let pk = keys.public_key();
        let coord = Coordinate::new(Kind::Custom(KIND_PINBOARD), pk).identifier("atlas");
        let a_tag = format!("30067:{}:atlas", pk.to_hex());
        let naddr = coord.to_bech32().unwrap();
        assert!(is_cyclic_board_pin(&a_tag, &naddr));
        assert_eq!(section_label_for_tag("day-2").as_deref(), Some("Day 2"));
        assert_eq!(section_label_for_tag("food").as_deref(), Some("Food & Coffee"));
    }
}
