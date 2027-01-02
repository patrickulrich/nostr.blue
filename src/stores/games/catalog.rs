//! Unified Nostr Games Directory & Endorsements store.
//!
//! Combines all three Nostr game discovery sources cleanly:
//! 1. **Gamestr live score discovery (`kind 30762` + `kind 5555`)** enriched with the
//!    curated Gamestr metadata registry (staged: `wss://relay.gamestr.io` Stage 1 →
//!    score mirrors + user pool Stage 2), plus automatic fallback listings for newly
//!    discovered unknown games.
//! 2. **NIP-89 `kind 31990`** game listings (tag-filtered so non-game handlers never
//!    saturate the limit) & `kind 31989` endorsements.
//! 3. **NIP-5D / NIP-5A playable in-app game napplets** (`kind 15129`/`35129`).

use nostrblue_protocol::CompactSortExt;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, EventBuilder, Filter, Kind, RelayUrl, SingleLetterTag, Tag};
use nostrblue_protocol::games::{
    build_games_from_scores, parse_game_endorsement, parse_game_listing, parse_game_score,
    GameListing, GameScore, KIND_GAMESTR_SCORE, KIND_GAME_LISTING, KIND_GAME_RECOMMENDATION,
    KIND_NIP133_SCORE,
};

use super::leaderboards::{build_global_score_filters, store_scores};
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::publish_queue::enqueue_builder;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::{nostr_client, nsite, relay};

/// O(1) reactive store of parsed game listings keyed by canonical coordinate.
pub static GAME_LISTINGS: GlobalEntityStore<String, GameListing> =
    Global::new(|| EntityMap::new(512));

/// Ordered list of canonical game coordinates.
pub static GAMES_ORDER: GlobalSignal<Vec<String>> = Signal::global(Vec::new);

/// Loading indicator for `/games` catalog discovery.
pub static GAMES_LOADING: GlobalSignal<bool> = Signal::global(|| false);

/// Unique endorser pubkeys per game coordinate (`kind 31989`).
pub static ENDORSEMENTS_BY_GAME: GlobalEntityStore<String, Vec<String>> =
    Global::new(|| EntityMap::new(512));

pub fn get_game_listing(coordinate: &str) -> Option<GameListing> {
    dioxus::core::Runtime::try_current()?;
    GAME_LISTINGS.resolve().get_tracked(coordinate)
}

pub fn get_endorsement_count(coordinate: &str) -> usize {
    if dioxus::core::Runtime::try_current().is_none() {
        return 0;
    }
    ENDORSEMENTS_BY_GAME
        .resolve()
        .get_tracked(coordinate)
        .map(|v| v.len())
        .unwrap_or(0)
}

pub fn list_all_game_listings() -> Vec<GameListing> {
    let order = GAMES_ORDER.read().clone();
    let store = GAME_LISTINGS.resolve();
    order
        .into_iter()
        .filter_map(|coord| store.get_tracked(&coord))
        .collect()
}

fn publish_directory_snapshot(
    scores: &[GameScore],
    extra_listings: &HashMap<String, GameListing>,
    endorsements: &HashMap<String, HashSet<String>>,
) -> Vec<GameListing> {
    let extra_vec: Vec<GameListing> = extra_listings.values().cloned().collect();
    let mut list = build_games_from_scores(scores, &extra_vec);

    // Preserve endorsement boost alongside live score activity.
    if !endorsements.is_empty() {
        let end_store = ENDORSEMENTS_BY_GAME.resolve();
        for (coord, pks) in endorsements {
            end_store.insert_entry(coord.clone(), pks.iter().cloned().collect());
        }
        list.sort_compact_by(|a, b| {
            let ea = endorsements.get(&a.coordinate).map(HashSet::len).unwrap_or(0);
            let eb = endorsements.get(&b.coordinate).map(HashSet::len).unwrap_or(0);
            b.featured
                .cmp(&a.featured)
                .then_with(|| (b.score_count > 0).cmp(&(a.score_count > 0)))
                .then_with(|| b.latest_score_at.cmp(&a.latest_score_at))
                .then_with(|| b.score_count.cmp(&a.score_count))
                .then_with(|| eb.cmp(&ea))
                .then_with(|| b.nsite_address.is_some().cmp(&a.nsite_address.is_some()))
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        });
    }

    let order: Vec<String> = list.iter().map(|g| g.coordinate.clone()).collect();
    {
        let store = GAME_LISTINGS.resolve();
        for g in &list {
            store.insert_entry(g.coordinate.clone(), g.clone());
        }
    }
    *GAMES_ORDER.write() = order;
    list
}

fn build_tagged_nip89_game_filters() -> Vec<Filter> {
    vec![
        Filter::new()
            .kind(Kind::Custom(KIND_GAME_LISTING))
            .custom_tags(
                SingleLetterTag::from_char('t').expect("valid tag"),
                vec![
                    "game".to_string(),
                    "games".to_string(),
                    "gaming".to_string(),
                    "gamestr".to_string(),
                    "arcade".to_string(),
                ],
            )
            .limit(100),
        Filter::new()
            .kind(Kind::Custom(KIND_GAME_LISTING))
            .custom_tags(
                SingleLetterTag::from_char('k').expect("valid tag"),
                vec![
                    KIND_GAMESTR_SCORE.to_string(),
                    KIND_NIP133_SCORE.to_string(),
                ],
            )
            .limit(100),
    ]
}

fn parse_and_dedup_scores(
    raw_events: impl IntoIterator<Item = Event>,
    seen_ids: &mut HashSet<nostr::event::EventId>,
    extra_listings: &HashMap<String, GameListing>,
) -> Vec<GameScore> {
    let listings_slice: Vec<GameListing> = extra_listings.values().cloned().collect();
    let mut parsed = Vec::new();
    for ev in raw_events {
        if seen_ids.insert(ev.id)
            && let Some(score) = parse_game_score(&ev, &listings_slice)
        {
            parsed.push(score);
        }
    }
    parsed
}

/// Unified staged `/games` hub loader:
/// - **Phase 0**: instant paint from curated Gamestr registry + local SDK DB + cached NIP-5D napplets.
/// - **Stage 1**: single unified `kind 30762` + `kind 5555` score query to `wss://relay.gamestr.io`
///   (`FetchProfile::Std`, 10s deadline) → updates Arcade grid, ScoreTicker, and Leaderboards immediately.
/// - **Stage 2**: parallel fan-out to Gamestr score mirrors + user pool (`30762`/`5555`/`33334`),
///   tag-filtered NIP-89 `31990` listings + `31989` endorsements, and NIP-5D `discover_sites(40)`.
pub async fn fetch_games_hub_feed() -> Result<Vec<GameListing>, String> {
    *GAMES_LOADING.write() = true;

    let Some(client) = nostr_client::get_client() else {
        *GAMES_LOADING.write() = false;
        return Err("Nostr client not initialized".to_string());
    };

    let score_filters = build_global_score_filters(1000, 500);
    let nip89_filters = build_tagged_nip89_game_filters();
    let endorsements_filter = Filter::new()
        .kind(Kind::Custom(KIND_GAME_RECOMMENDATION))
        .limit(200);

    let mut extra_listings: HashMap<String, GameListing> = HashMap::new();
    let mut endorsements: HashMap<String, HashSet<String>> = HashMap::new();
    let mut seen_score_ids: HashSet<nostr::event::EventId> = HashSet::new();
    let mut all_scores: Vec<GameScore> = Vec::new();

    // ── Phase 0: Instant paint from curated registry + local DB + cached NIP-5D napplets ──
    for f in &nip89_filters {
        if let Ok(db_evs) = client.database().query(f.clone()).await {
            for ev in db_evs {
                if let Some(g) = parse_game_listing(&ev)
                    && extra_listings
                        .get(&g.coordinate)
                        .is_none_or(|prev| g.created_at > prev.created_at)
                {
                    extra_listings.insert(g.coordinate.clone(), g);
                }
            }
        }
    }
    if let Ok(db_end) = client.database().query(endorsements_filter.clone()).await {
        for ev in db_end {
            if let Some((coord, pk)) = parse_game_endorsement(&ev) {
                endorsements.entry(coord).or_default().insert(pk);
            }
        }
    }
    for manifest in nsite::DISCOVERED_SITES.peek().clone() {
        if let Some(listing) = GameListing::from_game_nsite(&manifest) {
            extra_listings
                .entry(listing.coordinate.clone())
                .or_insert(listing);
        }
    }
    let mut db_score_events = Vec::new();
    for f in &score_filters {
        if let Ok(evs) = client.database().query(f.clone()).await {
            db_score_events.extend(evs);
        }
    }
    let db_parsed_scores =
        parse_and_dedup_scores(db_score_events, &mut seen_score_ids, &extra_listings);
    if !db_parsed_scores.is_empty() {
        store_scores(db_parsed_scores.clone());
        all_scores.extend(db_parsed_scores);
    }
    // Paint Phase 0 immediately so `/games` is never blank while relays respond.
    publish_directory_snapshot(&all_scores, &extra_listings, &endorsements);

    // ── Stage 1: Primary Gamestr relay (single unified score REQ, 10s deadline) ──
    if let Some(gamestr_url) = relay::specialty::ensure_games_relay_connected(&client)
        .await
        .and_then(|u| RelayUrl::parse(&u).ok())
        && let Ok(stage1_evs) = nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Targeted(vec![(gamestr_url, score_filters.clone())]),
            nostr_client::FetchProfile::Std,
        )
        .await
    {
        let stage1_scores =
            parse_and_dedup_scores(stage1_evs, &mut seen_score_ids, &extra_listings);
        if !stage1_scores.is_empty() {
            store_scores(stage1_scores.clone());
            all_scores.extend(stage1_scores);
            publish_directory_snapshot(&all_scores, &extra_listings, &endorsements);
        }
    }

    // ── Stage 2: Score mirrors + user pool + tag-filtered NIP-89 + NIP-5D napplets in parallel ──
    if *nostr_client::HAS_SIGNER.peek() {
        relay::wait_for_user_relays(Duration::from_secs(3), "games::fetch_games_hub_feed").await;
    }

    let mirror_scores_fut = async {
        let mirrors = relay::specialty::ensure_games_score_mirrors_connected(
            &client,
            Duration::from_secs(3),
        )
        .await;
        if mirrors.is_empty() {
            return Vec::new();
        }
        let mirror_filters = build_global_score_filters(500, 300);
        let targets: Vec<(RelayUrl, Vec<Filter>)> = mirrors
            .into_iter()
            .map(|url| (url, mirror_filters.clone()))
            .collect();
        nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Targeted(targets),
            nostr_client::FetchProfile::Ui,
        )
        .await
        .unwrap_or_default()
    };

    let pool_scores_fut = async {
        let pool_filters = build_global_score_filters(300, 200);
        nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Auto(pool_filters),
            nostr_client::FetchProfile::Ui,
        )
        .await
        .unwrap_or_default()
    };

    let nip89_fut = async {
        nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Auto(nip89_filters.clone()),
            nostr_client::FetchProfile::Discovery,
        )
        .await
        .unwrap_or_default()
    };

    let endorsements_fut = async {
        nostr_client::fetch(endorsements_filter.clone(), nostr_client::FetchProfile::Fast)
            .await
            .unwrap_or_default()
    };

    let nsite_fut = async { nsite::discover_sites(40).await.unwrap_or_default() };

    let (mirror_evs, pool_evs, nip89_evs, end_evs, sites) = futures::future::join5(
        mirror_scores_fut,
        pool_scores_fut,
        nip89_fut,
        endorsements_fut,
        nsite_fut,
    )
    .await;

    for ev in nip89_evs {
        if let Some(g) = parse_game_listing(&ev)
            && extra_listings
                .get(&g.coordinate)
                .is_none_or(|prev| g.created_at > prev.created_at)
        {
            extra_listings.insert(g.coordinate.clone(), g);
        }
    }
    for ev in end_evs {
        if let Some((coord, pk)) = parse_game_endorsement(&ev) {
            endorsements.entry(coord).or_default().insert(pk);
        }
    }
    for manifest in sites {
        if let Some(listing) = GameListing::from_game_nsite(&manifest) {
            extra_listings
                .entry(listing.coordinate.clone())
                .or_insert(listing);
        }
    }

    let stage2_scores = parse_and_dedup_scores(
        mirror_evs.into_iter().chain(pool_evs),
        &mut seen_score_ids,
        &extra_listings,
    );
    if !stage2_scores.is_empty() {
        store_scores(stage2_scores.clone());
        all_scores.extend(stage2_scores);
    }

    let final_list = publish_directory_snapshot(&all_scores, &extra_listings, &endorsements);
    *GAMES_LOADING.write() = false;
    Ok(final_list)
}

/// Backward-compatible alias calling [`fetch_games_hub_feed`].
pub async fn fetch_games_catalog() -> Result<Vec<GameListing>, String> {
    fetch_games_hub_feed().await
}

/// Publish a NIP-89 `kind 31989` endorsement for a game listing.
pub async fn endorse_game(listing: &GameListing) -> Result<(), String> {
    let d_tag = format!("game:{}", listing.d_tag);
    let tags = vec![
        Tag::identifier(d_tag),
        Tag::custom(
            "a",
            vec![
                listing.coordinate.clone(),
                relay::specialty::urls::GAMES_GAMESTR.to_string(),
                "web".to_string(),
            ],
        ),
        Tag::custom("alt", vec![format!("Recommended game: {}", listing.name)]),
    ];
    let builder = EventBuilder::new(Kind::Custom(KIND_GAME_RECOMMENDATION), "").tags(tags);
    let ev = enqueue_builder(builder, QueueEventType::Other("GameEndorsement".to_string())).await?;

    // Optimistic local update
    let pk_hex = ev.pubkey.to_hex();
    let end_store = ENDORSEMENTS_BY_GAME.resolve();
    let mut cur = end_store
        .peek_entry(&listing.coordinate)
        .unwrap_or_default();
    if !cur.contains(&pk_hex) {
        cur.push(pk_hex);
        end_store.insert_entry(listing.coordinate.clone(), cur);
    }
    Ok(())
}
