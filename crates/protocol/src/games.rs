//! Gamestr-aligned Nostr Games Directory, Endorsements & Verified Leaderboards.
//!
//! Pure protocol types & parsers (zero Dioxus/store dependencies):
//! - NIP-89 `kind 31990` Game Listings (`d`, `web`, `a`/`nsite`, `t`, `k`, JSON metadata)
//! - NIP-89 `kind 31989` Endorsements / Recommendations
//! - Gamestr `kind 30762` & NIP-133 `kind 33334` Game Scores & Verified Leaderboards
//!
//! Note: NIP-82 software binaries are intentionally excluded (reserved for 1.0.0).

use std::collections::HashMap;

use nostr::event::{Event, Kind, Tag};
use nostr::nips::nip01::Coordinate;
use nostr::nips::nip19::{Nip19Coordinate, ToBech32};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::nsite::{is_site_or_napplet_kind, parse_address_param, NsiteManifest};

/// NIP-89 Application / Game Handler listing.
pub const KIND_GAME_LISTING: u16 = 31990;
/// NIP-89 Application / Game Recommendation / Endorsement.
pub const KIND_GAME_RECOMMENDATION: u16 = 31989;
/// Gamestr high-score / game score event kind.
pub const KIND_GAMESTR_SCORE: u16 = 30762;
/// NIP-133 game score / achievement event kind.
pub const KIND_NIP133_SCORE: u16 = 33334;

/// Canonical genre filter chips for the `/games` Arcade tab.
pub const GAME_GENRES: &[&str] = &[
    "Arcade",
    "Action",
    "Puzzle",
    "Strategy",
    "RPG",
    "Card & Board",
    "Trivia",
    "Multiplayer",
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
    /// Developer pubkey hex (used to verify attested scores).
    pub developer_pubkey: String,
    /// Whether this listing came directly from a playable NIP-5A/5D manifest.
    #[serde(default)]
    pub is_nsite_native: bool,
}

impl GameListing {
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
                tl == g || (g == "card & board" && (tl == "card" || tl == "board" || tl == "chess"))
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
            is_nsite_native: true,
        })
    }
}

/// Normalized Gamestr (`kind 30762`) or NIP-133 (`kind 33334`) high score record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameScore {
    pub event_id: String,
    /// Player pubkey hex.
    pub pubkey: String,
    pub created_at: u64,
    /// Canonical game slug or listing coordinate (`d_tag` prefix / `game` tag / `a` tag).
    pub game_id: String,
    /// Optional human-readable game name resolved from tags or catalog.
    pub game_name: String,
    pub score: i64,
    pub score_display: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u64>,
    /// Source Nostr kind (`30762` Gamestr or `33334` NIP-133).
    pub source_kind: u16,
    /// True when signed/attested by the listed game developer's pubkey.
    pub verified_developer: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attesting_pubkey: Option<String>,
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
                || (gl == "arcade" && matches!(tl.as_str(), "arcade" | "casual" | "runner" | "platformer"))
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
        is_nsite_native: false,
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

/// Parse a Gamestr (`kind 30762`) or NIP-133 (`kind 33334`) score event and verify
/// whether it was signed/attested by the game's registered developer.
pub fn parse_game_score(event: &Event, known_listings: &[GameListing]) -> Option<GameScore> {
    let kind = event.kind.as_u16();
    if kind != KIND_GAMESTR_SCORE && kind != KIND_NIP133_SCORE {
        return None;
    }

    let json: Option<Value> = serde_json::from_str(event.content.trim()).ok();

    let mut d_tag = None::<String>;
    let mut game_slug = None::<String>;
    let mut game_coord = None::<String>;
    let mut score_val = None::<i64>;
    let mut mode = None::<String>;
    let mut level = None::<String>;
    let mut duration_secs = None::<u64>;
    let mut tagged_player = None::<String>;
    let mut game_name_tag = None::<String>;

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
            "d" if d_tag.is_none() => d_tag = Some(v.to_string()),
            "game" | "g" if game_slug.is_none() => game_slug = Some(v.to_string()),
            "game_name" | "title" if game_name_tag.is_none() => game_name_tag = Some(v.to_string()),
            "a" if game_coord.is_none() => game_coord = Some(v.to_string()),
            "score" | "points" if score_val.is_none() => {
                score_val = v.parse::<i64>().ok().or_else(|| {
                    v.parse::<f64>()
                        .ok()
                        .filter(|f| f.is_finite() && *f >= i64::MIN as f64 && *f <= i64::MAX as f64)
                        .map(|f| f.round() as i64)
                });
            }
            "mode" | "difficulty" if mode.is_none() => mode = Some(v.to_string()),
            "level" | "stage" if level.is_none() => level = Some(v.to_string()),
            "duration" | "time" if duration_secs.is_none() => duration_secs = v.parse::<u64>().ok(),
            "p" if tagged_player.is_none() => {
                if let Ok(pk) = nostr::key::PublicKey::from_hex(v) {
                    tagged_player = Some(pk.to_hex());
                }
            }
            _ => {}
        }
    }

    if score_val.is_none()
        && let Some(obj) = json.as_ref().and_then(Value::as_object)
    {
        if let Some(n) = obj.get("score").and_then(Value::as_i64) {
            score_val = Some(n);
        } else if let Some(s) = obj.get("score").and_then(Value::as_str) {
            score_val = s.trim().parse::<i64>().ok();
        }
        if game_slug.is_none()
            && let Some(g) = obj.get("game").and_then(Value::as_str)
        {
            game_slug = Some(g.trim().to_string());
        }
        if mode.is_none()
            && let Some(m) = obj.get("mode").and_then(Value::as_str)
        {
            mode = Some(m.trim().to_string());
        }
    }

    let score = score_val?;
    let inferred_game_id = game_coord
        .clone()
        .or(game_slug.clone())
        .or_else(|| {
            d_tag.as_deref().map(|d| {
                d.split(':').next().unwrap_or(d).trim().to_string()
            })
        })
        .filter(|s| !s.is_empty())?;

    let signer_hex = event.pubkey.to_hex();

    // Match against known game listings to resolve human name & developer verification.
    let exact_coord_listing = game_coord.as_deref().and_then(|c| {
        known_listings
            .iter()
            .find(|l| c.eq_ignore_ascii_case(&l.coordinate))
    });
    let matched_listing = exact_coord_listing.or_else(|| {
        known_listings.iter().find(|l| {
            l.coordinate.eq_ignore_ascii_case(&inferred_game_id)
                || l.d_tag.eq_ignore_ascii_case(&inferred_game_id)
                || l.name.eq_ignore_ascii_case(&inferred_game_id)
        })
    });

    // Verified developer check:
    // Require BOTH an exact coordinate reference (`a` tag or coordinate `inferred_game_id`)
    // AND cryptographic authorship by the listing's own publisher (`listing.pubkey`),
    // preventing slug/name-collision score spoofing across unrelated listings.
    let (player_pubkey, verified_developer, attesting_pubkey) = match exact_coord_listing.or_else(|| {
        known_listings
            .iter()
            .find(|l| l.coordinate.eq_ignore_ascii_case(&inferred_game_id))
    }) {
        Some(listing) if listing.pubkey.eq_ignore_ascii_case(&signer_hex) => {
            let player = tagged_player.unwrap_or_else(|| signer_hex.clone());
            (player, true, Some(signer_hex))
        }
        _ => (signer_hex, false, None),
    };

    let game_name = matched_listing
        .map(|l| l.name.clone())
        .or(game_name_tag)
        .unwrap_or_else(|| {
            inferred_game_id
                .rsplit(':')
                .next()
                .unwrap_or(&inferred_game_id)
                .replace(['-', '_'], " ")
        });

    let canonical_game_id = matched_listing
        .map(|l| l.coordinate.clone())
        .unwrap_or(inferred_game_id);

    Some(GameScore {
        event_id: event.id.to_hex(),
        pubkey: player_pubkey,
        created_at: event.created_at.as_secs(),
        game_id: canonical_game_id,
        game_name,
        score,
        score_display: format_score(score),
        mode,
        level,
        duration_secs,
        source_kind: kind,
        verified_developer,
        attesting_pubkey,
    })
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

/// Aggregate raw score events into a ranked per-player leaderboard (highest score wins,
/// tie-breaking by verified status then earliest timestamp).
pub fn aggregate_leaderboard(scores: &[GameScore], verified_only: bool) -> Vec<LeaderboardRow> {
    let mut per_player: HashMap<String, (GameScore, usize)> = HashMap::new();
    for s in scores {
        if verified_only && !s.verified_developer {
            continue;
        }
        per_player
            .entry(s.pubkey.clone())
            .and_modify(|(best, count)| {
                *count += 1;
                let better = s.score > best.score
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
    rows.sort_by(|(a, _), (b, _)| {
        b.score
            .cmp(&a.score)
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
}
