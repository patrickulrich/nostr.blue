//! Gamestr-aligned Nostr Games Directory, Endorsements & Verified Leaderboards.
//!
//! Pure protocol types & parsers (zero Dioxus/store dependencies):
//! - Gamestr `kind 30762` & legacy `kind 5555` score discovery + curated metadata registry
//! - NIP-89 `kind 31990` Game Listings (`d`, `web`, `a`/`nsite`, `t`, `k`, JSON metadata)
//! - NIP-89 `kind 31989` Endorsements / Recommendations
//! - NIP-5D playable in-app game napplets (`kind 15129`/`35129`)
//! - NIP-133 `kind 33334` Game Scores & Verified Leaderboards
//!
//! Note: NIP-82 software binaries are intentionally excluded (reserved for 1.0.0).

use crate::sort::CompactSortExt;
use std::collections::HashMap;

use nostr::event::{Event, Kind, Tag};
use nostr::nips::nip01::Coordinate;
use nostr::nips::nip19::{Nip19Coordinate, ToBech32};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use crate::games_registry::{
    all_kind_5555_tags, canonical_game_identifier, find_gamestr_game, find_gamestr_game_by_url,
    game_identifier_group, is_excluded_game, normalize_game_url, resolve_developer_pubkey_hex,
    GameListingSource, GamestrGameEntry, ScoreDirection, ScoreFormat, ScoreUnit, EXCLUDED_GAMES,
    GAME_IDENTIFIER_ALIASES, KNOWN_GAMESTR_GAMES,
};
use crate::nsite::{is_site_or_napplet_kind, parse_address_param, NsiteManifest};

/// NIP-89 Application / Game Handler listing.
pub const KIND_GAME_LISTING: u16 = 31990;
/// NIP-89 Application / Game Recommendation / Endorsement.
pub const KIND_GAME_RECOMMENDATION: u16 = 31989;
/// Gamestr high-score / game score event kind.
pub const KIND_GAMESTR_SCORE: u16 = 30762;
/// Legacy/dual-kind Nostr game score event kind (e.g., Word5, Unicorn vs Snakes).
pub const KIND_LEGACY_GAME_SCORE: u16 = 5555;
/// NIP-133 game score / achievement event kind.
pub const KIND_NIP133_SCORE: u16 = 33334;

/// Canonical genre filter chips for the `/games` Arcade tab.
pub const GAME_GENRES: &[&str] = &[
    "Arcade",
    "Action",
    "Puzzle",
    "Casual",
    "Shooter",
    "Strategy",
    "RPG",
    "Racing",
    "Card & Board",
    "Trivia",
    "Multiplayer",
    "Bitcoin",
    "Retro",
];

/// Keywords used to recognize game-related NIP-89 `31990` handlers and NIP-5D napplets.
const GAME_DISCOVERY_KEYWORDS: &[&str] = &[
    "game",
    "games",
    "gaming",
    "gamestr",
    "arcade",
    "puzzle",
    "strategy",
    "rpg",
    "chess",
    "trivia",
    "retro",
    "multiplayer",
    "platformer",
    "roguelike",
    "shooter",
    "boardgame",
    "cardgame",
];

/// How a game launches when the user taps Play.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GamePlayTarget {
    /// Launches inside nostr.blue's sandboxed NIP-5A/5D in-app browser with live signer support.
    InAppNsite(String),
    /// Opens an external HTTPS web game.
    ExternalWeb(String),
    /// Launches built-in Jester Nostr Chess (`/games/chess`).
    BuiltInChess,
}

/// Normalized NIP-89 `kind 31990` (or NIP-5D game napplet) directory listing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameListing {
    pub event_id: String,
    pub pubkey: String,
    pub d_tag: String,
    /// Canonical coordinate `<kind>:<pubkey>:<d_tag>`.
    pub coordinate: String,
    /// NIP-19 `naddr1...` (fallback: `coordinate`).
    pub naddr: String,
    pub created_at: u64,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_url: Option<String>,
    /// Linked NIP-5A/5D nsite address (enables 1-click "Play in App" + "Pin to Fast Pass").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nsite_address: Option<String>,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub supported_kinds: Vec<u16>,
    /// Developer pubkey hex (used to verify attested scores; empty when unknown).
    pub developer_pubkey: String,
    /// Optional human-readable developer name (when no Nostr pubkey is known).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub developer_label: Option<String>,
    /// Whether this listing came directly from a playable NIP-5A/5D manifest.
    #[serde(default)]
    pub is_nsite_native: bool,
    /// Number of observed score events for this game.
    #[serde(default)]
    pub score_count: usize,
    /// Best observed score (highest for `Desc`, lowest for `Asc`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_score: Option<i64>,
    /// Most recent score timestamp (`created_at` secs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_score_at: Option<u64>,
    #[serde(default)]
    pub score_direction: ScoreDirection,
    #[serde(default)]
    pub score_format: ScoreFormat,
    #[serde(default)]
    pub score_unit: ScoreUnit,
    #[serde(default)]
    pub player_signed: bool,
    #[serde(default)]
    pub featured: bool,
    #[serde(default)]
    pub source: GameListingSource,
}

impl GameListing {
    /// Construct a [`GameListing`] from a curated [`GamestrGameEntry`].
    pub fn from_gamestr_entry(entry: &GamestrGameEntry) -> Self {
        let dev_hex = resolve_developer_pubkey_hex(entry);
        let pubkey = entry
            .signing_pubkey
            .map(str::to_string)
            .unwrap_or_else(|| dev_hex.clone());
        let developer_label = if !entry.developer.is_empty() && !entry.developer.starts_with("npub1")
        {
            Some(entry.developer.to_string())
        } else {
            None
        };
        let tags: Vec<String> = entry
            .genres
            .iter()
            .map(|g| g.to_ascii_lowercase())
            .collect();
        let genres = infer_genres_from_tags(&tags);
        let image = sanitize_https_url(entry.image);
        let mut supported_kinds = vec![KIND_GAMESTR_SCORE];
        if entry.is_kind_5555 {
            supported_kinds.push(KIND_LEGACY_GAME_SCORE);
        }
        Self {
            event_id: String::new(),
            pubkey,
            d_tag: entry.slug.to_string(),
            coordinate: format!("gamestr:{}", entry.slug),
            naddr: entry.slug.to_string(),
            created_at: 0,
            name: entry.name.to_string(),
            about: Some(entry.description.to_string()),
            picture: image.clone(),
            banner: image,
            play_url: sanitize_https_url(entry.url),
            nsite_address: None,
            genres,
            tags,
            supported_kinds,
            developer_pubkey: dev_hex,
            developer_label,
            is_nsite_native: false,
            score_count: 0,
            top_score: None,
            latest_score_at: None,
            score_direction: entry.score_direction,
            score_format: entry.score_format,
            score_unit: entry.score_unit,
            player_signed: entry.player_signed,
            featured: entry.featured,
            source: GameListingSource::GamestrRegistry,
        }
    }

    pub fn play_target(&self) -> Option<GamePlayTarget> {
        if let Some(ref addr) = self.nsite_address {
            return Some(GamePlayTarget::InAppNsite(addr.clone()));
        }
        if let Some(ref url) = self.play_url {
            return Some(GamePlayTarget::ExternalWeb(url.clone()));
        }
        None
    }

    pub fn matches_genre(&self, genre: &str) -> bool {
        let g = genre.trim().to_ascii_lowercase();
        if g.is_empty() || g == "all" {
            return true;
        }
        self.genres.iter().any(|x| x.eq_ignore_ascii_case(&g))
            || self.tags.iter().any(|t| {
                let tl = t.to_ascii_lowercase();
                tl == g
                    || (g == "card & board"
                        && matches!(tl.as_str(), "card" | "cards" | "board" | "chess" | "poker"))
                    || (g == "multiplayer" && matches!(tl.as_str(), "multiplayer" | "player v player" | "pvp"))
                    || (g == "action" && matches!(tl.as_str(), "action" | "adventure" | "shooter"))
                    || (g == "strategy" && matches!(tl.as_str(), "strategy" | "simulation"))
            })
    }

    pub fn matches_query(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        self.name.to_ascii_lowercase().contains(&q)
            || self.d_tag.to_ascii_lowercase().contains(&q)
            || self
                .about
                .as_deref()
                .is_some_and(|a| a.to_ascii_lowercase().contains(&q))
            || self.genres.iter().any(|g| g.to_ascii_lowercase().contains(&q))
            || self.tags.iter().any(|t| t.to_ascii_lowercase().contains(&q))
    }

    /// Build a playable `GameListing` from a NIP-5A/5D manifest tagged as a game.
    pub fn from_game_nsite(manifest: &NsiteManifest) -> Option<Self> {
        let is_game = manifest
            .tags
            .iter()
            .any(|t| GAME_DISCOVERY_KEYWORDS.contains(&t.as_str()))
            || manifest
                .required_capabilities
                .iter()
                .chain(manifest.optional_capabilities.iter())
                .any(|c| {
                    matches!(
                        c,
                        crate::nsite::NappletCapability::SignEvent {
                            kind: Some(KIND_GAMESTR_SCORE | KIND_NIP133_SCORE)
                        }
                    )
                });
        if !is_game {
            return None;
        }
        let route_addr = manifest.target().to_route_address();
        let genres = infer_genres_from_tags(&manifest.tags);
        let d_tag = manifest
            .d_tag
            .clone()
            .unwrap_or_else(|| manifest.site_key());
        Some(Self {
            event_id: manifest.event_id.clone(),
            pubkey: manifest.pubkey.clone(),
            d_tag,
            coordinate: manifest.address_key(),
            naddr: route_addr.clone(),
            created_at: manifest.created_at,
            name: manifest.display_title(),
            about: manifest.description.clone(),
            picture: None,
            banner: None,
            play_url: None,
            nsite_address: Some(route_addr),
            genres,
            tags: manifest.tags.clone(),
            supported_kinds: vec![KIND_GAMESTR_SCORE],
            developer_pubkey: manifest.pubkey.clone(),
            developer_label: None,
            is_nsite_native: true,
            score_count: 0,
            top_score: None,
            latest_score_at: None,
            score_direction: ScoreDirection::Desc,
            score_format: ScoreFormat::Number,
            score_unit: ScoreUnit::Seconds,
            player_signed: false,
            featured: false,
            source: GameListingSource::Nsite,
        })
    }
}

/// Normalized Gamestr (`kind 30762`), legacy (`kind 5555`), or NIP-133 (`kind 33334`) score record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameScore {
    pub event_id: String,
    /// Player pubkey hex.
    pub pubkey: String,
    pub created_at: u64,
    /// Canonical game coordinate (`gamestr:<slug>` or `31990:<pk>:<d>`).
    pub game_id: String,
    /// Optional human-readable game name resolved from registry/catalog/tags.
    pub game_name: String,
    pub score: i64,
    pub score_display: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u64>,
    /// Source Nostr kind (`30762` Gamestr, `5555` legacy, or `33334` NIP-133).
    pub source_kind: u16,
    /// True when signed/attested by the game's authoritative developer/server pubkey.
    pub verified_developer: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attesting_pubkey: Option<String>,
    /// Canonical web play URL carried in NIP-73 `i` tag (for unknown game discovery).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_url: Option<String>,
    /// Hashtag / genre labels carried on the score event (`t` tags).
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub score_direction: ScoreDirection,
    #[serde(default)]
    pub score_format: ScoreFormat,
    #[serde(default)]
    pub score_unit: ScoreUnit,
}

/// Ranked player row produced by [`aggregate_leaderboard`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaderboardRow {
    pub rank: usize,
    pub player_pubkey: String,
    pub best_score: GameScore,
    pub submission_count: usize,
}

fn infer_genres_from_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for g in GAME_GENRES {
        let gl = g.to_ascii_lowercase();
        let matched = tags.iter().any(|t| {
            let tl = t.to_ascii_lowercase();
            tl == gl
                || (gl == "card & board"
                    && matches!(tl.as_str(), "card" | "cards" | "board" | "chess" | "poker"))
                || (gl == "arcade"
                    && matches!(tl.as_str(), "arcade" | "runner" | "platformer" | "endless" | "side-scroller"))
                || (gl == "multiplayer" && matches!(tl.as_str(), "multiplayer" | "player v player" | "pvp"))
                || (gl == "strategy" && matches!(tl.as_str(), "strategy" | "simulation"))
        });
        if matched && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(g)) {
            out.push((*g).to_string());
        }
    }
    out
}

fn sanitize_https_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        url::Url::parse(trimmed).ok().map(|u| u.to_string())
    } else {
        None
    }
}

/// Parse a NIP-89 `kind 31990` event into a [`GameListing`] if it represents a game.
pub fn parse_game_listing(event: &Event) -> Option<GameListing> {
    if event.kind.as_u16() != KIND_GAME_LISTING {
        return None;
    }

    let json: Option<Value> = serde_json::from_str(event.content.trim()).ok();
    let json_str = |keys: &[&str]| -> Option<String> {
        let obj = json.as_ref()?.as_object()?;
        for k in keys {
            if let Some(v) = obj
                .get(*k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(v.to_string());
            }
        }
        None
    };

    let mut d_tag = String::new();
    let mut name = json_str(&["display_name", "name", "title"]);
    let mut about = json_str(&["about", "description", "summary"]);
    let mut picture = json_str(&["picture", "icon", "image"]).and_then(|u| sanitize_https_url(&u));
    let mut banner = json_str(&["banner", "cover"]).and_then(|u| sanitize_https_url(&u));
    let mut play_url = json_str(&["website", "url", "play_url"]).and_then(|u| sanitize_https_url(&u));
    let mut nsite_address: Option<String> = None;
    // Always attribute publisher/developer authoritatively to the event's cryptographic signer;
    // never let an untrusted `p` tag spoof another developer's identity or score verification.
    let developer_pubkey = event.pubkey.to_hex();
    let mut tags_vec: Vec<String> = Vec::new();
    let mut supported_kinds: Vec<u16> = Vec::new();

    for tag in event.tags.iter() {
        let s = tag.as_slice();
        let Some(k) = s.first().map(String::as_str) else {
            continue;
        };
        let v = s.get(1).map(|x| x.trim()).unwrap_or("");
        match k {
            "d" if !v.is_empty() => d_tag = v.to_string(),
            "name" | "title" if name.is_none() && !v.is_empty() => name = Some(v.to_string()),
            "about" | "description" | "summary" if about.is_none() && !v.is_empty() => {
                about = Some(v.to_string())
            }
            "picture" | "image" | "icon" if picture.is_none() => {
                picture = sanitize_https_url(v);
            }
            "banner" | "cover" if banner.is_none() => {
                banner = sanitize_https_url(v);
            }
            "web" | "url" | "r" if play_url.is_none() => {
                // Strip NIP-89 `<bech32>` template placeholders BEFORE `Url::parse` so angle
                // brackets are not percent-encoded into `%3Cbech32%3E` or rejected.
                let stripped = v.split("<bech32>").next().unwrap_or(v);
                if let Some(u) = sanitize_https_url(stripped) {
                    play_url = Some(u);
                }
            }
            "nsite" if nsite_address.is_none() && !v.is_empty() => {
                if let Ok(target) = parse_address_param(v) {
                    nsite_address = Some(target.to_route_address());
                }
            }
            "a" if nsite_address.is_none() && !v.is_empty() => {
                if let Ok(target) = parse_address_param(v)
                    && is_site_or_napplet_kind(target.kind)
                {
                    nsite_address = Some(target.to_route_address());
                }
            }
            "k" => {
                if let Ok(kind_num) = v.parse::<u16>()
                    && !supported_kinds.contains(&kind_num)
                {
                    supported_kinds.push(kind_num);
                }
            }
            "t" | "genre" | "category" if !v.is_empty() => {
                let lower = v.to_ascii_lowercase();
                if !tags_vec.contains(&lower) {
                    tags_vec.push(lower);
                }
            }
            _ => {}
        }
    }

    if d_tag.is_empty() {
        d_tag = event.id.to_hex();
    }

    // Filter out non-game NIP-89 handlers (e.g. podcast/article/note apps) unless
    // they carry game tags, score kinds, or game keywords.
    let has_game_kind = supported_kinds
        .iter()
        .any(|k| matches!(*k, KIND_GAMESTR_SCORE | KIND_NIP133_SCORE | 30 | 64));
    let has_game_tag = tags_vec
        .iter()
        .any(|t| GAME_DISCOVERY_KEYWORDS.contains(&t.as_str()));
    let has_game_nsite = nsite_address.is_some()
        && (has_game_tag
            || name
                .as_deref()
                .is_some_and(|n| n.to_ascii_lowercase().contains("game")));
    if !has_game_kind && !has_game_tag && !has_game_nsite {
        return None;
    }

    // Must have either a playable web URL or an in-app nsite target.
    if play_url.is_none() && nsite_address.is_none() {
        return None;
    }

    let display_name = name.unwrap_or_else(|| d_tag.clone());
    let pubkey_hex = event.pubkey.to_hex();
    let coordinate = format!("{KIND_GAME_LISTING}:{pubkey_hex}:{d_tag}");
    let naddr = Coordinate::new(Kind::Custom(KIND_GAME_LISTING), event.pubkey)
        .identifier(d_tag.clone());
    let naddr_str = Nip19Coordinate::new(naddr, [])
        .to_bech32()
        .unwrap_or_else(|_| coordinate.clone());

    let genres = infer_genres_from_tags(&tags_vec);

    Some(GameListing {
        event_id: event.id.to_hex(),
        pubkey: pubkey_hex,
        d_tag,
        coordinate,
        naddr: naddr_str,
        created_at: event.created_at.as_secs(),
        name: display_name,
        about,
        picture,
        banner,
        play_url,
        nsite_address,
        genres,
        tags: tags_vec,
        supported_kinds,
        developer_pubkey,
        developer_label: None,
        is_nsite_native: false,
        score_count: 0,
        top_score: None,
        latest_score_at: None,
        score_direction: ScoreDirection::Desc,
        score_format: ScoreFormat::Number,
        score_unit: ScoreUnit::Seconds,
        player_signed: false,
        featured: false,
        source: GameListingSource::Nip89,
    })
}

/// Extract the endorsed game coordinate (`31990:<pk>:<d>`) from a NIP-89 `kind 31989` event.
pub fn parse_game_endorsement(event: &Event) -> Option<(String, String)> {
    if event.kind.as_u16() != KIND_GAME_RECOMMENDATION {
        return None;
    }
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(String::as_str) == Some("a")
            && let Some(coord) = s.get(1)
            && coord.starts_with("31990:")
        {
            return Some((coord.to_string(), event.pubkey.to_hex()));
        }
    }
    None
}

fn parse_numeric_score(v: &str) -> Option<i64> {
    let trimmed = v.trim();
    trimmed.parse::<i64>().ok().or_else(|| {
        trimmed
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite() && *f >= i64::MIN as f64 && *f <= i64::MAX as f64)
            .map(|f| f.round() as i64)
    })
}

/// Parse a Gamestr (`kind 30762`), legacy (`kind 5555`), or NIP-133 (`kind 33334`)
/// score event, attributing players cleanly (`p` tag on `30762`, event pubkey on
/// `5555`/`33334`) and verifying developer attestation against both NIP-89 listings
/// and the curated Gamestr registry.
pub fn parse_game_score(event: &Event, known_listings: &[GameListing]) -> Option<GameScore> {
    let kind = event.kind.as_u16();
    if kind != KIND_GAMESTR_SCORE && kind != KIND_LEGACY_GAME_SCORE && kind != KIND_NIP133_SCORE {
        return None;
    }

    let json: Option<Value> = serde_json::from_str(event.content.trim()).ok();

    let mut d_tag = None::<String>;
    let mut game_slug = None::<String>;
    let mut game_coord = None::<String>;
    let mut mode = None::<String>;
    let mut level = None::<String>;
    let mut duration_secs = None::<u64>;
    let mut tagged_player = None::<String>;
    let mut game_name_tag = None::<String>;
    let mut nip73_url = None::<String>;
    let mut t_tags: Vec<String> = Vec::new();
    let mut numeric_tags: HashMap<String, i64> = HashMap::new();

    for tag in event.tags.iter() {
        let s = tag.as_slice();
        let Some(k) = s.first().map(String::as_str) else {
            continue;
        };
        let v = s.get(1).map(|x| x.trim()).unwrap_or("");
        if v.is_empty() {
            continue;
        }
        match k {
            "state" if v.eq_ignore_ascii_case("invalidated") || v.eq_ignore_ascii_case("retired") => {
                return None;
            }
            "cheated" if v.eq_ignore_ascii_case("true") => {
                return None;
            }
            "d" if d_tag.is_none() => d_tag = Some(v.to_string()),
            "game" | "g" if game_slug.is_none() => game_slug = Some(v.to_string()),
            "game_name" | "title" if game_name_tag.is_none() => game_name_tag = Some(v.to_string()),
            "a" if game_coord.is_none() => game_coord = Some(v.to_string()),
            "i" if nip73_url.is_none() => {
                if let Some(u) = sanitize_https_url(v) {
                    nip73_url = Some(u);
                }
            }
            "t" => {
                if !t_tags.iter().any(|existing| existing == v) {
                    t_tags.push(v.to_string());
                }
            }
            "mode" | "difficulty" if mode.is_none() => mode = Some(v.to_string()),
            "level" | "stage" | "board" if level.is_none() => level = Some(v.to_string()),
            "duration" | "time" => {
                if duration_secs.is_none() {
                    duration_secs = v.parse::<u64>().ok();
                }
                if let Some(n) = parse_numeric_score(v) {
                    numeric_tags.entry(k.to_ascii_lowercase()).or_insert(n);
                }
            }
            "p" if tagged_player.is_none() => {
                if let Ok(pk) = nostr::key::PublicKey::from_hex(v) {
                    tagged_player = Some(pk.to_hex());
                }
            }
            other => {
                if let Some(n) = parse_numeric_score(v) {
                    numeric_tags.entry(other.to_ascii_lowercase()).or_insert(n);
                }
            }
        }
    }

    if let Some(obj) = json.as_ref().and_then(Value::as_object) {
        if let Some(n) = obj
            .get("score")
            .and_then(Value::as_i64)
            .or_else(|| obj.get("score").and_then(Value::as_str).and_then(parse_numeric_score))
        {
            numeric_tags.entry("score".to_string()).or_insert(n);
        }
        if game_slug.is_none()
            && let Some(g) = obj.get("game").and_then(Value::as_str)
            && !g.trim().is_empty()
        {
            game_slug = Some(g.trim().to_string());
        }
        if mode.is_none()
            && let Some(m) = obj.get("mode").and_then(Value::as_str)
            && !m.trim().is_empty()
        {
            mode = Some(m.trim().to_string());
        }
    }

    let signer_hex = event.pubkey.to_hex();

    // Legacy `kind 5555` score handling (Word5, Unicorn vs Snakes, etc.):
    // must match a known kind-5555 registry entry via `game` or `t` tag.
    if kind == KIND_LEGACY_GAME_SCORE {
        let matched_5555 = game_slug
            .as_deref()
            .and_then(find_gamestr_game)
            .filter(|e| e.is_kind_5555)
            .or_else(|| {
                t_tags
                    .iter()
                    .find_map(|t| find_gamestr_game(t).filter(|e| e.is_kind_5555))
            })?;
        let score = numeric_tags
            .get(&matched_5555.score_tag.to_ascii_lowercase())
            .copied()
            .or_else(|| numeric_tags.get("score").copied())?;
        return Some(GameScore {
            event_id: event.id.to_hex(),
            pubkey: signer_hex,
            created_at: event.created_at.as_secs(),
            game_id: format!("gamestr:{}", matched_5555.slug),
            game_name: matched_5555.name.to_string(),
            score,
            score_display: format_score_with(
                score,
                matched_5555.score_format,
                matched_5555.score_unit,
            ),
            mode,
            level,
            duration_secs,
            source_kind: kind,
            verified_developer: false,
            attesting_pubkey: None,
            game_url: nip73_url.or_else(|| sanitize_https_url(matched_5555.url)),
            tags: t_tags,
            score_direction: matched_5555.score_direction,
            score_format: matched_5555.score_format,
            score_unit: matched_5555.score_unit,
        });
    }

    // Resolve raw game identifier for `kind 30762` / `kind 33334`.
    let raw_slug = game_slug.clone().or_else(|| {
        d_tag.as_deref().map(|d| {
            d.split(':').next().unwrap_or(d).trim().to_string()
        })
    });
    if let Some(ref s) = raw_slug
        && is_excluded_game(s)
    {
        return None;
    }

    let registry_entry = raw_slug
        .as_deref()
        .and_then(find_gamestr_game)
        .or_else(|| nip73_url.as_deref().and_then(find_gamestr_game_by_url));

    let inferred_slug = registry_entry
        .map(|e| e.slug.to_string())
        .or_else(|| raw_slug.as_deref().map(canonical_game_identifier))
        .filter(|s| !s.is_empty());

    let inferred_game_id = game_coord
        .clone()
        .or(inferred_slug.clone())
        .filter(|s| !s.is_empty())?;
    if is_excluded_game(&inferred_game_id) {
        return None;
    }

    let preferred_score_tag = registry_entry
        .map(|e| e.score_tag.to_ascii_lowercase())
        .unwrap_or_else(|| "score".to_string());
    let score = numeric_tags
        .get(&preferred_score_tag)
        .copied()
        .or_else(|| numeric_tags.get("score").copied())
        .or_else(|| numeric_tags.get("points").copied())?;

    // Match against known NIP-89 / NIP-5D / Gamestr listings.
    let exact_coord_listing = game_coord.as_deref().and_then(|c| {
        known_listings
            .iter()
            .find(|l| c.eq_ignore_ascii_case(&l.coordinate))
    });
    let matched_listing = exact_coord_listing.or_else(|| {
        known_listings.iter().find(|l| {
            l.coordinate.eq_ignore_ascii_case(&inferred_game_id)
                || inferred_slug
                    .as_deref()
                    .is_some_and(|slug| l.d_tag.eq_ignore_ascii_case(slug))
                || l.name.eq_ignore_ascii_case(&inferred_game_id)
        })
    });

    // Player attribution & developer verification:
    // 1. Exact NIP-89 `a` tag signed by listing's publisher -> verified.
    // 2. Gamestr `30762` matching a non-player-signed registry entry's `signing_pubkey` -> verified.
    // 3. Gamestr `30762` always carries the player in `["p", hex]` (fallback to signer).
    let (player_pubkey, verified_developer, attesting_pubkey) =
        if let Some(listing) = exact_coord_listing.or_else(|| {
            known_listings
                .iter()
                .find(|l| l.coordinate.eq_ignore_ascii_case(&inferred_game_id))
        }) && !listing.pubkey.is_empty()
            && listing.pubkey.eq_ignore_ascii_case(&signer_hex)
            && !listing.player_signed
        {
            let player = tagged_player.unwrap_or_else(|| signer_hex.clone());
            (player, true, Some(signer_hex))
        } else if kind == KIND_GAMESTR_SCORE {
            let is_verified_gamestr = registry_entry.is_some_and(|e| {
                !e.player_signed
                    && e.signing_pubkey
                        .is_some_and(|auth_pk| auth_pk.eq_ignore_ascii_case(&signer_hex))
            });
            let player = tagged_player.unwrap_or_else(|| signer_hex.clone());
            let attester = is_verified_gamestr.then_some(signer_hex);
            (player, is_verified_gamestr, attester)
        } else {
            (signer_hex, false, None)
        };

    let (score_direction, score_format, score_unit) = if let Some(entry) = registry_entry {
        (entry.score_direction, entry.score_format, entry.score_unit)
    } else if let Some(listing) = matched_listing {
        (
            listing.score_direction,
            listing.score_format,
            listing.score_unit,
        )
    } else {
        (ScoreDirection::Desc, ScoreFormat::Number, ScoreUnit::Seconds)
    };

    let game_name = registry_entry
        .map(|e| e.name.to_string())
        .or_else(|| matched_listing.map(|l| l.name.clone()))
        .or(game_name_tag)
        .unwrap_or_else(|| humanize_game_slug(inferred_slug.as_deref().unwrap_or(&inferred_game_id)));

    let canonical_game_id = if let Some(listing) = matched_listing {
        listing.coordinate.clone()
    } else if let Some(entry) = registry_entry {
        format!("gamestr:{}", entry.slug)
    } else if let Some(slug) = inferred_slug {
        format!("gamestr:{slug}")
    } else {
        inferred_game_id
    };

    Some(GameScore {
        event_id: event.id.to_hex(),
        pubkey: player_pubkey,
        created_at: event.created_at.as_secs(),
        game_id: canonical_game_id,
        game_name,
        score,
        score_display: format_score_with(score, score_format, score_unit),
        mode,
        level,
        duration_secs,
        source_kind: kind,
        verified_developer,
        attesting_pubkey,
        game_url: nip73_url.or_else(|| registry_entry.and_then(|e| sanitize_https_url(e.url))),
        tags: t_tags,
        score_direction,
        score_format,
        score_unit,
    })
}

fn humanize_game_slug(raw: &str) -> String {
    let base = raw.rsplit(':').next().unwrap_or(raw).trim();
    base.split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Format a raw integer score according to a game's [`ScoreFormat`] and [`ScoreUnit`].
pub fn format_score_with(score: i64, format: ScoreFormat, unit: ScoreUnit) -> String {
    if format == ScoreFormat::Time && score >= 0 {
        let total_centis: u64 = match unit {
            ScoreUnit::Milliseconds => ((score as u64).saturating_add(5)) / 10,
            ScoreUnit::Seconds => (score as u64).saturating_mul(100),
        };
        let minutes = total_centis / 6000;
        let rem_centis = total_centis % 6000;
        let secs = rem_centis / 100;
        let centis = rem_centis % 100;
        if minutes > 0 {
            return format!("{minutes}:{secs:02}.{centis:02}");
        }
        return format!("{secs}.{centis:02}s");
    }
    format_score(score)
}

/// Format an integer score with thousands separators (`12,450`).
pub fn format_score(score: i64) -> String {
    let neg = score < 0;
    let digits = score.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    for (idx, ch) in digits.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if neg {
        out.push('-');
    }
    out.chars().rev().collect()
}

/// Build the unified `/games` directory by combining:
/// 1. Curated Gamestr game metadata (`KNOWN_GAMESTR_GAMES`),
/// 2. Live `kind 30762` / `kind 5555` / `kind 33334` score activity (including
///    synthesizing fallback listings for newly discovered unknown Nostr games),
/// 3. NIP-89 `kind 31990` game listings & NIP-5D game napplets (`extra_listings`).
pub fn build_games_from_scores(
    scores: &[GameScore],
    extra_listings: &[GameListing],
) -> Vec<GameListing> {
    let mut by_coord: HashMap<String, GameListing> = HashMap::new();

    // 1. Seed curated Gamestr registry entries.
    for entry in KNOWN_GAMESTR_GAMES {
        let listing = GameListing::from_gamestr_entry(entry);
        by_coord.insert(listing.coordinate.clone(), listing);
    }

    // 2. Merge NIP-89 `31990` & NIP-5D napplet listings without duplicating curated games.
    for extra in extra_listings {
        if is_excluded_game(&extra.d_tag) || is_excluded_game(&extra.name) {
            continue;
        }
        let matching_key = by_coord
            .iter()
            .find(|(_, existing)| {
                existing.coordinate.eq_ignore_ascii_case(&extra.coordinate)
                    || existing.d_tag.eq_ignore_ascii_case(&extra.d_tag)
                    || (extra.play_url.is_some()
                        && existing.play_url.as_deref().map(normalize_game_url)
                            == extra.play_url.as_deref().map(normalize_game_url))
            })
            .map(|(k, _)| k.clone());

        if let Some(key) = matching_key {
            if let Some(existing) = by_coord.get_mut(&key) {
                // Enrich existing registry entry with playable NIP-5D nsite address when present.
                if existing.nsite_address.is_none() && extra.nsite_address.is_some() {
                    existing.nsite_address = extra.nsite_address.clone();
                    existing.is_nsite_native = extra.is_nsite_native;
                }
                if existing.about.is_none() && extra.about.is_some() {
                    existing.about = extra.about.clone();
                }
                if existing.picture.is_none() && extra.picture.is_some() {
                    existing.picture = extra.picture.clone();
                }
                if existing.banner.is_none() && extra.banner.is_some() {
                    existing.banner = extra.banner.clone();
                }
            }
        } else {
            by_coord.insert(extra.coordinate.clone(), extra.clone());
        }
    }

    // 3. Aggregate live score stats and synthesize clean fallback listings for unknown games.
    for score in scores {
        let raw_slug = score
            .game_id
            .strip_prefix("gamestr:")
            .unwrap_or(&score.game_id);
        if is_excluded_game(raw_slug) || is_excluded_game(&score.game_name) {
            continue;
        }
        let key = if by_coord.contains_key(&score.game_id) {
            score.game_id.clone()
        } else if let Some(found) = by_coord
            .iter()
            .find(|(_, g)| {
                g.d_tag.eq_ignore_ascii_case(raw_slug)
                    || (score.game_url.is_some()
                        && g.play_url.as_deref().map(normalize_game_url)
                            == score.game_url.as_deref().map(normalize_game_url))
            })
            .map(|(k, _)| k.clone())
        {
            found
        } else {
            let slug = canonical_game_identifier(raw_slug);
            let coord = format!("gamestr:{slug}");
            let tags: Vec<String> = score
                .tags
                .iter()
                .map(|t| t.to_ascii_lowercase())
                .collect();
            let genres = infer_genres_from_tags(&tags);
            let dev_pk = score.attesting_pubkey.clone().unwrap_or_default();
            by_coord.insert(
                coord.clone(),
                GameListing {
                    event_id: String::new(),
                    pubkey: dev_pk.clone(),
                    d_tag: slug.clone(),
                    coordinate: coord.clone(),
                    naddr: slug,
                    created_at: score.created_at,
                    name: score.game_name.clone(),
                    about: None,
                    picture: None,
                    banner: None,
                    play_url: score.game_url.clone(),
                    nsite_address: None,
                    genres,
                    tags,
                    supported_kinds: vec![score.source_kind],
                    developer_pubkey: dev_pk,
                    developer_label: None,
                    is_nsite_native: false,
                    score_count: 0,
                    top_score: None,
                    latest_score_at: None,
                    score_direction: score.score_direction,
                    score_format: score.score_format,
                    score_unit: score.score_unit,
                    player_signed: !score.verified_developer,
                    featured: false,
                    source: GameListingSource::GamestrScore,
                },
            );
            coord
        };

        if let Some(listing) = by_coord.get_mut(&key) {
            listing.score_count += 1;
            listing.latest_score_at = Some(
                listing
                    .latest_score_at
                    .map_or(score.created_at, |prev| prev.max(score.created_at)),
            );
            if listing.play_url.is_none() && score.game_url.is_some() {
                listing.play_url = score.game_url.clone();
            }
            let is_better = match (listing.top_score, listing.score_direction) {
                (None, _) => true,
                (Some(prev), ScoreDirection::Desc) => score.score > prev,
                (Some(prev), ScoreDirection::Asc) => score.score < prev,
            };
            if is_better {
                listing.top_score = Some(score.score);
            }
        }
    }

    let mut list: Vec<GameListing> = by_coord.into_values().collect();
    list.sort_compact_by(|a, b| {
        b.featured
            .cmp(&a.featured)
            .then_with(|| (b.score_count > 0).cmp(&(a.score_count > 0)))
            .then_with(|| b.latest_score_at.cmp(&a.latest_score_at))
            .then_with(|| b.score_count.cmp(&a.score_count))
            .then_with(|| b.nsite_address.is_some().cmp(&a.nsite_address.is_some()))
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    list
}

/// Aggregate raw score events into a ranked per-player leaderboard (descending).
pub fn aggregate_leaderboard(scores: &[GameScore], verified_only: bool) -> Vec<LeaderboardRow> {
    aggregate_leaderboard_with_direction(scores, verified_only, ScoreDirection::Desc)
}

/// Aggregate raw score events into a ranked per-player leaderboard respecting
/// [`ScoreDirection::Desc`] (highest wins) or [`ScoreDirection::Asc`] (lowest wins,
/// e.g. fastest time).
pub fn aggregate_leaderboard_with_direction(
    scores: &[GameScore],
    verified_only: bool,
    direction: ScoreDirection,
) -> Vec<LeaderboardRow> {
    let mut per_player: HashMap<String, (GameScore, usize)> = HashMap::new();
    for s in scores {
        if verified_only && !s.verified_developer {
            continue;
        }
        per_player
            .entry(s.pubkey.clone())
            .and_modify(|(best, count)| {
                *count += 1;
                let better_score = match direction {
                    ScoreDirection::Desc => s.score > best.score,
                    ScoreDirection::Asc => s.score < best.score,
                };
                let better = better_score
                    || (s.score == best.score && s.verified_developer && !best.verified_developer)
                    || (s.score == best.score
                        && s.verified_developer == best.verified_developer
                        && s.created_at < best.created_at);
                if better {
                    *best = s.clone();
                }
            })
            .or_insert_with(|| (s.clone(), 1));
    }

    let mut rows: Vec<(GameScore, usize)> = per_player.into_values().collect();
    rows.sort_compact_by(|(a, _), (b, _)| {
        let score_ord = match direction {
            ScoreDirection::Desc => b.score.cmp(&a.score),
            ScoreDirection::Asc => a.score.cmp(&b.score),
        };
        score_ord
            .then_with(|| b.verified_developer.cmp(&a.verified_developer))
            .then_with(|| a.created_at.cmp(&b.created_at))
    });

    rows.into_iter()
        .enumerate()
        .map(|(i, (best_score, submission_count))| LeaderboardRow {
            rank: i + 1,
            player_pubkey: best_score.pubkey.clone(),
            best_score,
            submission_count,
        })
        .collect()
}

/// Build tags & JSON content for submitting a NIP-89 `kind 31990` game listing.
#[allow(clippy::too_many_arguments)]
pub fn build_game_listing_event_parts(
    d_tag: &str,
    name: &str,
    about: &str,
    picture: Option<&str>,
    banner: Option<&str>,
    play_url: Option<&str>,
    nsite_address: Option<&str>,
    genres: &[String],
    supports_gamestr_scores: bool,
    supports_nip133_scores: bool,
) -> (String, Vec<Tag>) {
    let mut meta = serde_json::Map::new();
    meta.insert("name".to_string(), Value::String(name.trim().to_string()));
    if !about.trim().is_empty() {
        meta.insert("about".to_string(), Value::String(about.trim().to_string()));
    }
    if let Some(p) = picture.map(str::trim).filter(|s| !s.is_empty()) {
        meta.insert("picture".to_string(), Value::String(p.to_string()));
    }
    if let Some(b) = banner.map(str::trim).filter(|s| !s.is_empty()) {
        meta.insert("banner".to_string(), Value::String(b.to_string()));
    }
    if let Some(u) = play_url.map(str::trim).filter(|s| !s.is_empty()) {
        meta.insert("website".to_string(), Value::String(u.to_string()));
    }
    let content = Value::Object(meta).to_string();

    let mut tags = vec![
        Tag::identifier(d_tag.trim().to_string()),
        Tag::custom("name", vec![name.trim().to_string()]),
        Tag::custom("t", vec!["game".to_string()]),
        Tag::custom("t", vec!["gamestr".to_string()]),
        Tag::custom("alt", vec![format!("Nostr Game: {}", name.trim())]),
    ];
    if let Some(u) = play_url.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("web", vec![u.to_string()]));
    }
    if let Some(ns) = nsite_address.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(target) = parse_address_param(ns) {
            tags.push(Tag::custom("a", vec![target.address_key()]));
            tags.push(Tag::custom("nsite", vec![target.to_route_address()]));
        } else {
            tags.push(Tag::custom("nsite", vec![ns.to_string()]));
        }
    }
    for g in genres {
        let lower = g.trim().to_ascii_lowercase();
        if !lower.is_empty() {
            tags.push(Tag::custom("t", vec![lower]));
        }
    }
    if supports_gamestr_scores {
        tags.push(Tag::custom("k", vec![KIND_GAMESTR_SCORE.to_string()]));
    }
    if supports_nip133_scores {
        tags.push(Tag::custom("k", vec![KIND_NIP133_SCORE.to_string()]));
    }

    (content, tags)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;

    #[test]
    fn parses_game_listing_with_nsite_and_genres() {
        let dev = Keys::generate();
        let nsite_coord = format!("35129:{}:space-blaster", dev.public_key().to_hex());
        let (content, tags) = build_game_listing_event_parts(
            "space-blaster",
            "Space Blaster",
            "Retro arcade shooter with Lightning zaps",
            Some("https://example.com/icon.png"),
            None,
            Some("https://example.com/play"),
            Some(&nsite_coord),
            &["Arcade".into(), "Retro".into()],
            true,
            false,
        );
        let ev = EventBuilder::new(Kind::Custom(KIND_GAME_LISTING), content)
            .tags(tags)
            .finalize(&dev)
            .unwrap();
        let listing = parse_game_listing(&ev).expect("should parse game listing");
        assert_eq!(listing.name, "Space Blaster");
        assert!(listing.nsite_address.is_some());
        assert!(matches!(listing.play_target(), Some(GamePlayTarget::InAppNsite(_))));
        assert!(listing.matches_genre("Arcade"));
        assert!(listing.matches_genre("Retro"));
        assert!(listing.supported_kinds.contains(&KIND_GAMESTR_SCORE));
    }

    #[test]
    fn verifies_developer_attested_scores_and_ranks_leaderboard() {
        let dev = Keys::generate();
        let alice = Keys::generate();
        let bob = Keys::generate();

        let (content, tags) = build_game_listing_event_parts(
            "tetris-nostr",
            "Nostr Blocks",
            "Falling blocks",
            None,
            None,
            Some("https://blocks.example"),
            None,
            &["Puzzle".into()],
            true,
            true,
        );
        let listing_ev = EventBuilder::new(Kind::Custom(KIND_GAME_LISTING), content)
            .tags(tags)
            .finalize(&dev)
            .unwrap();
        let listing = parse_game_listing(&listing_ev).unwrap();

        // Developer-attested score for Alice (verified = true)
        let ev_alice = EventBuilder::new(Kind::Custom(KIND_GAMESTR_SCORE), "")
            .tags([
                Tag::identifier("tetris-nostr:classic"),
                Tag::custom("a", vec![listing.coordinate.clone()]),
                Tag::custom("score", vec!["42500".to_string()]),
                Tag::public_key(alice.public_key()),
            ])
            .finalize(&dev)
            .unwrap();

        // Self-reported NIP-133 score by Bob (verified = false)
        let ev_bob = EventBuilder::new(Kind::Custom(KIND_NIP133_SCORE), "")
            .tags([
                Tag::identifier("tetris-nostr"),
                Tag::custom("score", vec!["99000".to_string()]),
            ])
            .finalize(&bob)
            .unwrap();

        let s_alice = parse_game_score(&ev_alice, std::slice::from_ref(&listing)).unwrap();
        assert!(s_alice.verified_developer);
        assert_eq!(s_alice.pubkey, alice.public_key().to_hex());
        assert_eq!(s_alice.score_display, "42,500");

        let s_bob = parse_game_score(&ev_bob, std::slice::from_ref(&listing)).unwrap();
        assert!(!s_bob.verified_developer);
        assert_eq!(s_bob.source_kind, KIND_NIP133_SCORE);

        let all_board = aggregate_leaderboard(&[s_alice.clone(), s_bob.clone()], false);
        assert_eq!(all_board.len(), 2);
        assert_eq!(all_board[0].player_pubkey, bob.public_key().to_hex());
        assert_eq!(all_board[1].rank, 2);

        let verified_board = aggregate_leaderboard(&[s_alice, s_bob], true);
        assert_eq!(verified_board.len(), 1);
        assert_eq!(verified_board[0].player_pubkey, alice.public_key().to_hex());
    }

    #[test]
    fn parses_gamestr_30762_kind5555_filters_invalidated_and_builds_directory() {
        let player = Keys::generate();
        let dev_other = Keys::generate();

        // 1. Gamestr 30762 score with `p` tag player attribution + NIP-73 `i` tag (unknown game -> synthesized!)
        let unknown_ev = EventBuilder::new(Kind::Custom(KIND_GAMESTR_SCORE), "")
            .tags([
                Tag::identifier(format!("pixel-hopper:{}:arcade", player.public_key().to_hex())),
                Tag::custom("game", vec!["pixel-hopper".to_string()]),
                Tag::custom("score", vec!["15200".to_string()]),
                Tag::custom("i", vec!["https://pixelhopper.example/play".to_string()]),
                Tag::custom("k", vec!["web".to_string()]),
                Tag::custom("t", vec!["arcade".to_string()]),
                Tag::public_key(player.public_key()),
            ])
            .finalize(&dev_other)
            .unwrap();
        let unknown_score = parse_game_score(&unknown_ev, &[]).expect("unknown 30762 parses");
        assert_eq!(unknown_score.pubkey, player.public_key().to_hex());
        assert_eq!(unknown_score.game_id, "gamestr:pixel-hopper");
        assert_eq!(
            unknown_score.game_url.as_deref(),
            Some("https://pixelhopper.example/play")
        );

        // 2. Kind 5555 legacy scores: Word5 (streak) and Unicorn vs Snakes (UvS alias + time ms + asc)
        let word5_ev = EventBuilder::new(Kind::Custom(KIND_LEGACY_GAME_SCORE), "")
            .tags([
                Tag::custom("t", vec!["word5".to_string()]),
                Tag::custom("streak", vec!["14".to_string()]),
            ])
            .finalize(&player)
            .unwrap();
        let w5 = parse_game_score(&word5_ev, &[]).expect("word5 kind 5555 parses");
        assert_eq!(w5.game_id, "gamestr:word5");
        assert_eq!(w5.score, 14);
        assert_eq!(w5.source_kind, KIND_LEGACY_GAME_SCORE);

        let uvs_fast_ev = EventBuilder::new(Kind::Custom(KIND_LEGACY_GAME_SCORE), "")
            .tags([
                Tag::custom("t", vec!["UvS".to_string()]),
                Tag::custom("time", vec!["65432".to_string()]),
                Tag::custom("difficulty", vec!["normal".to_string()]),
            ])
            .finalize(&player)
            .unwrap();
        let uvs_slow_ev = EventBuilder::new(Kind::Custom(KIND_LEGACY_GAME_SCORE), "")
            .tags([
                Tag::custom("t", vec!["UvS".to_string()]),
                Tag::custom("time", vec!["120000".to_string()]),
            ])
            .finalize(&dev_other)
            .unwrap();
        let uvs_fast = parse_game_score(&uvs_fast_ev, &[]).expect("uvs fast parses");
        let uvs_slow = parse_game_score(&uvs_slow_ev, &[]).expect("uvs slow parses");
        assert_eq!(uvs_fast.game_id, "gamestr:unicornvssnakes");
        assert_eq!(uvs_fast.score_display, "1:05.43");
        assert_eq!(uvs_slow.score_display, "2:00.00");

        let asc_board = aggregate_leaderboard_with_direction(
            &[uvs_slow.clone(), uvs_fast.clone()],
            false,
            ScoreDirection::Asc,
        );
        assert_eq!(asc_board[0].player_pubkey, player.public_key().to_hex());

        // 3. Invalidated, cheated, and excluded games are dropped cleanly.
        let invalidated = EventBuilder::new(Kind::Custom(KIND_GAMESTR_SCORE), "")
            .tags([
                Tag::custom("game", vec!["blockstr".to_string()]),
                Tag::custom("score", vec!["999999".to_string()]),
                Tag::custom("state", vec!["invalidated".to_string()]),
            ])
            .finalize(&player)
            .unwrap();
        assert!(parse_game_score(&invalidated, &[]).is_none());

        let cheated = EventBuilder::new(Kind::Custom(KIND_LEGACY_GAME_SCORE), "")
            .tags([
                Tag::custom("t", vec!["UvS".to_string()]),
                Tag::custom("time", vec!["100".to_string()]),
                Tag::custom("cheated", vec!["true".to_string()]),
            ])
            .finalize(&player)
            .unwrap();
        assert!(parse_game_score(&cheated, &[]).is_none());

        let excluded = EventBuilder::new(Kind::Custom(KIND_GAMESTR_SCORE), "")
            .tags([
                Tag::custom("game", vec!["snake-lcd".to_string()]),
                Tag::custom("score", vec!["500".to_string()]),
            ])
            .finalize(&player)
            .unwrap();
        assert!(parse_game_score(&excluded, &[]).is_none());

        // 4. `build_games_from_scores` merges curated registry + synthesized unknown game.
        let directory = build_games_from_scores(&[unknown_score, w5, uvs_fast], &[]);
        assert!(directory.iter().any(|g| g.d_tag == "blockstr"));
        assert!(directory.iter().any(|g| g.d_tag == "sats-man"));
        let hopper = directory
            .iter()
            .find(|g| g.d_tag == "pixel-hopper")
            .expect("unknown game synthesized");
        assert_eq!(hopper.score_count, 1);
        assert_eq!(hopper.name, "Pixel Hopper");
        assert_eq!(
            hopper.play_url.as_deref(),
            Some("https://pixelhopper.example/play")
        );
    }
}
