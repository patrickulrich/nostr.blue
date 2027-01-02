//! Gamestr (`kind 30762`), legacy (`kind 5555`) & NIP-133 (`kind 33334`) high-score
//! ingestion & leaderboards store.

use nostrblue_protocol::CompactSortExt;
use std::collections::HashSet;
use std::time::Duration;

use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind, PublicKey, RelayUrl, SingleLetterTag};
use nostrblue_protocol::games::{
    all_kind_5555_tags, canonical_game_identifier, find_gamestr_game, game_identifier_group,
    parse_game_score, GameListing, GameScore, ScoreDirection, KIND_GAMESTR_SCORE,
    KIND_LEGACY_GAME_SCORE, KIND_NIP133_SCORE,
};

use super::catalog::list_all_game_listings;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::{nostr_client, relay};

/// Per-game score list keyed by canonical `game_id` / listing coordinate.
pub static GAME_SCORES: GlobalEntityStore<String, Vec<GameScore>> =
    Global::new(|| EntityMap::new(256));

/// Global recent high-score feed powering the Live High-Score Ticker & Global Leaderboard.
pub static RECENT_HIGH_SCORES: GlobalSignal<Vec<GameScore>> = Signal::global(Vec::new);

pub fn get_scores_for_game(game_id: &str) -> Vec<GameScore> {
    if dioxus::core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    GAME_SCORES
        .resolve()
        .get_tracked(game_id)
        .unwrap_or_default()
}

pub(crate) fn store_scores(parsed: Vec<GameScore>) {
    if parsed.is_empty() {
        return;
    }
    let mut recent = RECENT_HIGH_SCORES.peek().clone();
    let mut seen_recent: HashSet<String> = recent.iter().map(|s| s.event_id.clone()).collect();
    let score_store = GAME_SCORES.resolve();

    for score in parsed {
        let mut game_list = score_store.peek_entry(&score.game_id).unwrap_or_default();
        if !game_list.iter().any(|x| x.event_id == score.event_id) {
            let direction = score.score_direction;
            game_list.push(score.clone());
            game_list.sort_compact_by(|a, b| {
                let ord = match direction {
                    ScoreDirection::Desc => b.score.cmp(&a.score),
                    ScoreDirection::Asc => a.score.cmp(&b.score),
                };
                ord.then_with(|| b.created_at.cmp(&a.created_at))
            });
            score_store.insert_entry(score.game_id.clone(), game_list);
        }
        if seen_recent.insert(score.event_id.clone()) {
            recent.push(score);
        }
    }
    recent.sort_compact_by_key(|s| std::cmp::Reverse(s.created_at));
    recent.truncate(200);
    *RECENT_HIGH_SCORES.write() = recent;
}

/// Ingest a single live score event received from `use_relay_subscription_to`.
pub fn ingest_live_score(event: &Event) {
    let listings = list_all_game_listings();
    if let Some(parsed) = parse_game_score(event, &listings) {
        store_scores(vec![parsed]);
    }
}

/// Build the unified Stage-1 / Stage-2 score discovery filters matching Gamestr's
/// `kind 30762` + `#t`-scoped `kind 5555` + `kind 33334` protocol.
pub(crate) fn build_global_score_filters(limit_30762: usize, limit_5555: usize) -> Vec<Filter> {
    let mut filters = vec![
        Filter::new()
            .kind(Kind::Custom(KIND_GAMESTR_SCORE))
            .limit(limit_30762),
    ];
    let tags_5555 = all_kind_5555_tags();
    if !tags_5555.is_empty() {
        filters.push(
            Filter::new()
                .kind(Kind::Custom(KIND_LEGACY_GAME_SCORE))
                .custom_tags(SingleLetterTag::from_char('t').expect("valid tag"), tags_5555)
                .limit(limit_5555),
        );
    }
    filters.push(
        Filter::new()
            .kind(Kind::Custom(KIND_NIP133_SCORE))
            .limit(100),
    );
    filters
}

/// Fetch recent Gamestr (`30762`), legacy (`5555`), and NIP-133 (`33334`) high scores globally.
#[allow(dead_code)]
pub async fn fetch_recent_scores(limit: usize) -> Result<Vec<GameScore>, String> {
    let Some(client) = nostr_client::get_client() else {
        return Err("Nostr client not initialized".to_string());
    };
    let listings = list_all_game_listings();
    let filters = build_global_score_filters(limit.max(200), limit.max(100));

    let mut raw_events = Vec::new();
    for f in &filters {
        if let Ok(db) = client.database().query(f.clone()).await {
            raw_events.extend(db);
        }
    }

    if let Some(gamestr_url) = relay::specialty::ensure_games_relay_connected(&client)
        .await
        .and_then(|u| RelayUrl::parse(&u).ok())
        && let Ok(extra) = nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Targeted(vec![(gamestr_url, filters.clone())]),
            nostr_client::FetchProfile::Std,
        )
        .await
    {
        raw_events.extend(extra);
    }

    let mirrors =
        relay::specialty::ensure_games_score_mirrors_connected(&client, Duration::from_secs(3))
            .await;
    if !mirrors.is_empty() {
        let targets: Vec<(RelayUrl, Vec<Filter>)> = mirrors
            .into_iter()
            .map(|url| (url, filters.clone()))
            .collect();
        if let Ok(mirror_evs) = nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Targeted(targets),
            nostr_client::FetchProfile::Ui,
        )
        .await
        {
            raw_events.extend(mirror_evs);
        }
    }

    let mut seen = HashSet::new();
    let mut parsed = Vec::new();
    for ev in raw_events {
        if seen.insert(ev.id)
            && let Some(score) = parse_game_score(&ev, &listings)
        {
            parsed.push(score);
        }
    }
    store_scores(parsed.clone());
    Ok(parsed)
}

/// Build Gamestr-aligned per-game score filters:
/// - NIP-73 `#i` URL filter (`kind 30762`) for modern Gamestr scores
/// - Author filter (`authors: [signing_pubkey]`) for pre-NIP-73 server-signed scores
/// - `kind 5555` `#t` aliases filter for legacy/dual-kind games (`word5`, `unicornvssnakes`)
/// - NIP-89 `#a` & NIP-133 `#d` filters for `kind 31990` / `kind 33334` games
fn build_per_game_score_filters(game: &GameListing) -> Vec<Filter> {
    let mut filters = Vec::new();
    let canonical_slug = canonical_game_identifier(&game.d_tag);
    let registry_entry = find_gamestr_game(&canonical_slug);

    // 1. NIP-73 `#i` URL query (both exact URL and trimmed-slash variant).
    if let Some(ref raw_url) = game.play_url {
        let trimmed = raw_url.trim();
        let no_slash = trimmed.trim_end_matches('/');
        let mut urls = Vec::new();
        if !trimmed.is_empty() {
            urls.push(trimmed.to_string());
        }
        if !no_slash.is_empty() && !urls.iter().any(|u| u == no_slash) {
            urls.push(no_slash.to_string());
        }
        let with_slash = format!("{no_slash}/");
        if !no_slash.is_empty() && !urls.iter().any(|u| u == &with_slash) {
            urls.push(with_slash);
        }
        if !urls.is_empty() {
            filters.push(
                Filter::new()
                    .kind(Kind::Custom(KIND_GAMESTR_SCORE))
                    .custom_tags(SingleLetterTag::from_char('i').expect("valid tag"), urls)
                    .limit(500),
            );
        }
    }

    // 2. Server-signed Gamestr games: query by authoritative `signing_pubkey`
    //    so pre-NIP-73 events (without an `i` tag) are always captured.
    if let Some(signing_hex) = registry_entry.and_then(|e| e.signing_pubkey)
        && let Ok(pk) = PublicKey::from_hex(signing_hex)
    {
        filters.push(
            Filter::new()
                .kind(Kind::Custom(KIND_GAMESTR_SCORE))
                .author(pk)
                .limit(500),
        );
    }

    // 3. Kind 5555 legacy / dual-kind games (e.g. `word5`, `unicornvssnakes` / `UvS`).
    if registry_entry.is_some_and(|e| e.is_kind_5555) {
        let aliases = game_identifier_group(&canonical_slug);
        if !aliases.is_empty() {
            filters.push(
                Filter::new()
                    .kind(Kind::Custom(KIND_LEGACY_GAME_SCORE))
                    .custom_tags(SingleLetterTag::from_char('t').expect("valid tag"), aliases)
                    .limit(500),
            );
        }
    }

    // 4. NIP-89 `a` tag and NIP-133 `d` tag queries (for 31990 / 33334 games).
    if game.coordinate.starts_with("31990:") {
        filters.push(
            Filter::new()
                .kinds([
                    Kind::Custom(KIND_GAMESTR_SCORE),
                    Kind::Custom(KIND_NIP133_SCORE),
                ])
                .custom_tag(
                    SingleLetterTag::from_char('a').expect("valid tag"),
                    game.coordinate.clone(),
                )
                .limit(200),
        );
    }
    filters.push(
        Filter::new()
            .kinds([
                Kind::Custom(KIND_GAMESTR_SCORE),
                Kind::Custom(KIND_NIP133_SCORE),
            ])
            .identifier(game.d_tag.clone())
            .limit(200),
    );

    // 5. Fallback recent 30762 sweep for player-signed games that omit NIP-73 `i` tags.
    if game.player_signed {
        filters.push(
            Filter::new()
                .kind(Kind::Custom(KIND_GAMESTR_SCORE))
                .limit(500),
        );
    }

    filters
}

fn score_matches_game(score: &GameScore, game: &GameListing) -> bool {
    let canonical = canonical_game_identifier(&game.d_tag);
    let gamestr_coord = format!("gamestr:{canonical}");
    score.game_id.eq_ignore_ascii_case(&game.coordinate)
        || score.game_id.eq_ignore_ascii_case(&gamestr_coord)
        || score
            .game_id
            .strip_prefix("gamestr:")
            .is_some_and(|slug| canonical_game_identifier(slug).eq_ignore_ascii_case(&canonical))
}

/// Fetch scores targeting a single game listing using staged Gamestr queries
/// (Stage 1: `wss://relay.gamestr.io` with 10s deadline; Stage 2: score mirrors + user pool).
pub async fn fetch_scores_for_game(game: &GameListing) -> Result<Vec<GameScore>, String> {
    let Some(client) = nostr_client::get_client() else {
        return Err("Nostr client not initialized".to_string());
    };
    let mut listings = list_all_game_listings();
    if !listings.iter().any(|l| l.coordinate == game.coordinate) {
        listings.push(game.clone());
    }
    let filters = build_per_game_score_filters(game);

    let mut seen_ids: HashSet<nostr::event::EventId> = HashSet::new();
    let mut parsed_all: Vec<GameScore> = Vec::new();
    let mut ingest_events = |events: Vec<Event>| {
        let mut batch = Vec::new();
        for ev in events {
            if seen_ids.insert(ev.id)
                && let Some(score) = parse_game_score(&ev, &listings)
                && score_matches_game(&score, game)
            {
                batch.push(score);
            }
        }
        if !batch.is_empty() {
            store_scores(batch.clone());
            parsed_all.extend(batch);
        }
    };

    // Phase 0: Local DB warm hit
    let mut db_events = Vec::new();
    for f in &filters {
        if let Ok(db) = client.database().query(f.clone()).await {
            db_events.extend(db);
        }
    }
    ingest_events(db_events);

    // Stage 1: Dedicated Gamestr relay (sequential REQ handling, 10s deadline)
    if let Some(gamestr_url) = relay::specialty::ensure_games_relay_connected(&client)
        .await
        .and_then(|u| RelayUrl::parse(&u).ok())
        && let Ok(stage1) = nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Targeted(vec![(gamestr_url, filters.clone())]),
            nostr_client::FetchProfile::Std,
        )
        .await
    {
        ingest_events(stage1);
    }

    // Stage 2: Score mirror relays + user pool in parallel
    let mirrors =
        relay::specialty::ensure_games_score_mirrors_connected(&client, Duration::from_secs(3))
            .await;
    let mirror_fut = async {
        if mirrors.is_empty() {
            return Vec::new();
        }
        let targets: Vec<(RelayUrl, Vec<Filter>)> = mirrors
            .into_iter()
            .map(|url| (url, filters.clone()))
            .collect();
        nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Targeted(targets),
            nostr_client::FetchProfile::Ui,
        )
        .await
        .unwrap_or_default()
    };
    let pool_fut = async {
        nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Auto(filters.clone()),
            nostr_client::FetchProfile::Ui,
        )
        .await
        .unwrap_or_default()
    };
    let (mirror_evs, pool_evs) = futures::future::join(mirror_fut, pool_fut).await;
    ingest_events(mirror_evs);
    ingest_events(pool_evs);

    Ok(parsed_all)
}
