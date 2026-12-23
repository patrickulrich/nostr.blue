//! Gamestr (`kind 30762`) & NIP-133 (`kind 33334`) high-score ingestion & leaderboards store.

use std::collections::HashSet;

use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind, RelayUrl};
use nostrblue_protocol::games::{
    parse_game_score, GameScore, KIND_GAMESTR_SCORE, KIND_NIP133_SCORE,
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
    if dioxus_core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    GAME_SCORES
        .resolve()
        .get_tracked(game_id)
        .unwrap_or_default()
}

fn store_scores(parsed: Vec<GameScore>) {
    if parsed.is_empty() {
        return;
    }
    let mut recent = RECENT_HIGH_SCORES.peek().clone();
    let mut seen_recent: HashSet<String> = recent.iter().map(|s| s.event_id.clone()).collect();
    let score_store = GAME_SCORES.resolve();

    for score in parsed {
        let mut game_list = score_store.peek_entry(&score.game_id).unwrap_or_default();
        if !game_list.iter().any(|x| x.event_id == score.event_id) {
            game_list.push(score.clone());
            game_list.sort_by(|a, b| {
                b.score
                    .cmp(&a.score)
                    .then_with(|| b.created_at.cmp(&a.created_at))
            });
            score_store.insert_entry(score.game_id.clone(), game_list);
        }
        if seen_recent.insert(score.event_id.clone()) {
            recent.push(score);
        }
    }
    recent.sort_by_key(|s| std::cmp::Reverse(s.created_at));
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

/// Fetch recent Gamestr (`30762`) and NIP-133 (`33334`) high scores globally.
pub async fn fetch_recent_scores(limit: usize) -> Result<Vec<GameScore>, String> {
    let Some(client) = nostr_client::get_client() else {
        return Err("Nostr client not initialized".to_string());
    };
    let listings = list_all_game_listings();
    let filter = Filter::new()
        .kinds([
            Kind::Custom(KIND_GAMESTR_SCORE),
            Kind::Custom(KIND_NIP133_SCORE),
        ])
        .limit(limit.max(40));

    let mut raw_events = client
        .database()
        .query(filter.clone())
        .await
        .map(|evs| evs.into_iter().collect::<Vec<_>>())
        .unwrap_or_default();

    if let Ok(pool_evs) = nostr_client::fetch(filter.clone(), nostr_client::FetchProfile::Fast).await {
        raw_events.extend(pool_evs);
    }

    if let Some(gamestr_url) = relay::specialty::ensure_games_relay_connected(&client)
        .await
        .and_then(|u| RelayUrl::parse(&u).ok())
        && let Ok(extra) = nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Targeted(vec![(gamestr_url, vec![filter])]),
            nostr_client::FetchProfile::Fast,
        )
        .await
    {
        raw_events.extend(extra);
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

/// Fetch scores specifically targeting a single game listing (by coordinate or slug).
pub async fn fetch_scores_for_game(coordinate: &str, d_tag: &str) -> Result<Vec<GameScore>, String> {
    let Some(client) = nostr_client::get_client() else {
        return Err("Nostr client not initialized".to_string());
    };
    let listings = list_all_game_listings();
    let by_a = Filter::new()
        .kinds([
            Kind::Custom(KIND_GAMESTR_SCORE),
            Kind::Custom(KIND_NIP133_SCORE),
        ])
        .custom_tag(
            nostr_sdk::prelude::SingleLetterTag::from_char('a').expect("valid tag"),
            coordinate,
        )
        .limit(100);
    let by_d = Filter::new()
        .kinds([
            Kind::Custom(KIND_GAMESTR_SCORE),
            Kind::Custom(KIND_NIP133_SCORE),
        ])
        .identifier(d_tag)
        .limit(100);

    let mut raw_events = Vec::new();
    for f in [&by_a, &by_d] {
        if let Ok(db) = client.database().query(f.clone()).await {
            raw_events.extend(db);
        }
    }
    if let Ok(net) = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![by_a.clone(), by_d.clone()]),
        nostr_client::FetchProfile::Fast,
    )
    .await
    {
        raw_events.extend(net);
    }
    if let Some(gamestr_url) = relay::specialty::ensure_games_relay_connected(&client)
        .await
        .and_then(|u| RelayUrl::parse(&u).ok())
        && let Ok(extra) = nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Targeted(vec![(gamestr_url, vec![by_a, by_d])]),
            nostr_client::FetchProfile::Fast,
        )
        .await
    {
        raw_events.extend(extra);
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
