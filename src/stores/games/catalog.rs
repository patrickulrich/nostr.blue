//! NIP-89 `kind 31990` Game Directory & `kind 31989` Endorsements store.
//!
//! Queries both the local DB, `wss://relay.gamestr.io` (`GOSSIP`-only), user pool
//! relays, AND discovered NIP-5D game napplets so playable in-app napplets surface
//! automatically alongside NIP-89 web games.

use std::collections::{HashMap, HashSet};

use dioxus::prelude::*;
use nostr_sdk::prelude::{EventBuilder, Filter, Kind, RelayUrl, Tag};
use nostrblue_protocol::games::{
    parse_game_endorsement, parse_game_listing, GameListing, KIND_GAME_LISTING,
    KIND_GAME_RECOMMENDATION,
};

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::publish_queue::enqueue_builder;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::{nostr_client, nsite, relay};

/// O(1) reactive store of parsed game listings keyed by canonical coordinate.
pub static GAME_LISTINGS: GlobalEntityStore<String, GameListing> =
    Global::new(|| EntityMap::new(512));

/// Ordered list of canonical game coordinates (sorted by endorsements + recency).
pub static GAMES_ORDER: GlobalSignal<Vec<String>> = Signal::global(Vec::new);

/// Loading indicator for `/games` catalog discovery.
pub static GAMES_LOADING: GlobalSignal<bool> = Signal::global(|| false);

/// Unique endorser pubkeys per game coordinate (`kind 31989`).
pub static ENDORSEMENTS_BY_GAME: GlobalEntityStore<String, Vec<String>> =
    Global::new(|| EntityMap::new(512));

pub fn get_game_listing(coordinate: &str) -> Option<GameListing> {
    dioxus_core::Runtime::try_current()?;
    GAME_LISTINGS.resolve().get_tracked(coordinate)
}

pub fn get_endorsement_count(coordinate: &str) -> usize {
    if dioxus_core::Runtime::try_current().is_none() {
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

/// Fetch `kind 31990` game listings, `kind 31989` endorsements, and playable
/// NIP-5D game napplets across local DB, `wss://relay.gamestr.io`, and user relays.
pub async fn fetch_games_catalog() -> Result<Vec<GameListing>, String> {
    *GAMES_LOADING.write() = true;

    let Some(client) = nostr_client::get_client() else {
        *GAMES_LOADING.write() = false;
        return Err("Nostr client not initialized".to_string());
    };

    let mut gamestr_relays = Vec::new();
    if let Some(url) = relay::specialty::ensure_games_relay_connected(&client).await {
        gamestr_relays.push(url);
    }

    let listings_filter = Filter::new()
        .kind(Kind::Custom(KIND_GAME_LISTING))
        .limit(150);
    let endorsements_filter = Filter::new()
        .kind(Kind::Custom(KIND_GAME_RECOMMENDATION))
        .limit(200);

    let mut merged: HashMap<String, GameListing> = HashMap::new();
    let mut endorsements: HashMap<String, HashSet<String>> = HashMap::new();

    // 1. Local DB warm hit
    if let Ok(db_evs) = client.database().query(listings_filter.clone()).await {
        for ev in db_evs {
            if let Some(g) = parse_game_listing(&ev)
                && merged
                    .get(&g.coordinate)
                    .is_none_or(|prev| g.created_at > prev.created_at)
            {
                merged.insert(g.coordinate.clone(), g);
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

    // 2. Network fetch (Gamestr GOSSIP relay + general pool)
    let mut fetched_listings = nostr_client::fetch(
        listings_filter.clone(),
        nostr_client::FetchProfile::Discovery,
    )
    .await
    .unwrap_or_default();
    if let Some(url) = gamestr_relays.first().and_then(|u| RelayUrl::parse(u).ok())
        && let Ok(extra) = nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Targeted(vec![(url, vec![listings_filter])]),
            nostr_client::FetchProfile::Fast,
        )
        .await
    {
        fetched_listings.extend(extra);
    }

    for ev in fetched_listings {
        if let Some(g) = parse_game_listing(&ev)
            && merged
                .get(&g.coordinate)
                .is_none_or(|prev| g.created_at > prev.created_at)
        {
            merged.insert(g.coordinate.clone(), g);
        }
    }

    let mut fetched_endorsements = nostr_client::fetch(
        endorsements_filter.clone(),
        nostr_client::FetchProfile::Fast,
    )
    .await
    .unwrap_or_default();
    if let Some(url) = gamestr_relays.first().and_then(|u| RelayUrl::parse(u).ok())
        && let Ok(extra) = nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Targeted(vec![(url, vec![endorsements_filter])]),
            nostr_client::FetchProfile::Fast,
        )
        .await
    {
        fetched_endorsements.extend(extra);
    }

    for ev in fetched_endorsements {
        if let Some((coord, pk)) = parse_game_endorsement(&ev) {
            endorsements.entry(coord).or_default().insert(pk);
        }
    }

    // 3. Merge playable NIP-5D / NIP-5A game napplets discovered via Pillar 2
    let existing_nsites: HashSet<String> = merged
        .values()
        .filter_map(|g| g.nsite_address.clone())
        .collect();
    let sites_snap = nsite::DISCOVERED_SITES.peek().clone();
    let sites = if sites_snap.is_empty() {
        nsite::discover_sites(40).await.unwrap_or_default()
    } else {
        sites_snap
    };
    for manifest in sites {
        if let Some(listing) = GameListing::from_game_nsite(&manifest)
            && !listing
                .nsite_address
                .as_ref()
                .is_some_and(|addr| existing_nsites.contains(addr))
        {
            merged
                .entry(listing.coordinate.clone())
                .or_insert(listing);
        }
    }

    // Write endorsements into GlobalEntityStore
    {
        let end_store = ENDORSEMENTS_BY_GAME.resolve();
        for (coord, pks) in &endorsements {
            end_store.insert_entry(coord.clone(), pks.iter().cloned().collect());
        }
    }

    let mut list: Vec<GameListing> = merged.into_values().collect();
    list.sort_by(|a, b| {
        let ea = endorsements.get(&a.coordinate).map(HashSet::len).unwrap_or(0);
        let eb = endorsements.get(&b.coordinate).map(HashSet::len).unwrap_or(0);
        eb.cmp(&ea)
            .then_with(|| b.nsite_address.is_some().cmp(&a.nsite_address.is_some()))
            .then_with(|| b.created_at.cmp(&a.created_at))
    });

    let order: Vec<String> = list.iter().map(|g| g.coordinate.clone()).collect();
    {
        let store = GAME_LISTINGS.resolve();
        for g in &list {
            store.insert_entry(g.coordinate.clone(), g.clone());
        }
    }
    *GAMES_ORDER.write() = order;
    *GAMES_LOADING.write() = false;
    Ok(list)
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
