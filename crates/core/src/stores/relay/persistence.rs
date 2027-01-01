//! Disk persistence + boot-time seeding for relay lists.
//!
//! Implements an emit-backup-on-start pattern: the user's
//! relay lists are persisted to a localStorage mirror and the SDK local DB on
//! every network refresh, then **seeded synchronously at boot** before the
//! first `connect()`. This eliminates the `USER_RELAYS_APPLIED` readiness race
//! (the architectural root cause of issue #351): the gate flips immediately
//! because the pool already contains the user's relays.
//!
//! # Two-tier seed
//!
//! | Tier | Source | Lists | Durability |
//! |------|--------|-------|------------|
//! | 1 — localStorage mirror | Per-pubkey keys `nostr.blue/relays/{pubkey}/{list}` | `RelayListMetadata` (10002+10050), search, blocked, outbox, favorites, indexer, proxy, trusted, broadcast (Nostr portion) | Survives SDK DB eviction (the 50k-cap on web) |
//! | 2 — SDK DB | `client.database().query(...)` | All of the above (supplemental; public-tag lists only) | Instant; backed by IndexedDB/NDB |
//!
//! The NIP-51 private lists (indexer/proxy/trusted/broadcast, kinds
//! 10086/10087/10089/10088) are mirrored as the **decrypted** URL lists —
//! same trust domain as the existing plaintext search/blocked mirrors, and
//! it keeps the boot seed free of any signer dependency (decrypting
//! ciphertext at boot would risk a disruptive NIP-07 prompt / NIP-46
//! timeout). They therefore have no tier-2 DB component. For broadcast,
//! only the Nostr kind-10088 portion is mirrored; the local-only broadcast
//! list keeps its own legacy key so the two union at boot.
//!
//! # Async-safety (Dioxus `WritableRef`)
//!
//! The seeder is split into a **collect** phase (all `await`s — DB queries) and
//! a **write** phase (synchronous signal writes, no `await`s between them).
//! Holding a `GlobalSignal::write()` guard across an `.await` panics with
//! `BorrowMutError` if the render loop or a woken task touches the same signal.

use std::sync::Arc;

use dioxus::prelude::ReadableExt;
use nostr_sdk::client::{Client};
use nostr_sdk::prelude::{Filter, Kind, PublicKey, RelayUrl};


use super::nip65::{
    parse_dm_relay_list, parse_relay_list_event, RelayListMetadata, BLOCKED_RELAYS,
    BROADCAST_RELAYS, FAVORITE_RELAYS, INDEXER_RELAYS, OUTBOX_RELAYS, PROXY_RELAYS,
    SEARCH_RELAYS, TRUSTED_RELAYS, USER_RELAY_METADATA,
};
use crate::platform::storage;

// ---------------------------------------------------------------------------
// Key helpers (per-pubkey namespacing)
// ---------------------------------------------------------------------------

fn metadata_key(pk: &PublicKey) -> String {
    format!("nostr.blue/relays/{}/metadata", pk.to_hex())
}

fn list_key(pk: &PublicKey, list: &str) -> String {
    format!("nostr.blue/relays/{}/{}", pk.to_hex(), list)
}

// ---------------------------------------------------------------------------
// Mirror persistence (call after every network refresh / settings change)
// ---------------------------------------------------------------------------

fn has_real_metadata_timestamp(meta: &RelayListMetadata) -> bool {
    meta.updated_at > 0 || meta.dm_relays_updated_at > 0
}

/// Whether the localStorage metadata mirror should be overwritten with
/// `incoming`, given the currently-mirrored list (if any).
///
/// Both `updated_at == 0` AND `dm_relays_updated_at == 0` is the defaults
/// sentinel: a failure fallback stores DEFAULT relays with zero timestamps
/// (real network fetches carry the kind-10002 `updated_at` and/or kind-10050
/// `dm_relays_updated_at`). A defaults snapshot must never durably overwrite
/// a real mirrored list — including users who only published kind-10050.
fn should_persist_metadata(
    incoming: &RelayListMetadata,
    existing: Option<&RelayListMetadata>,
) -> bool {
    if has_real_metadata_timestamp(incoming) {
        return true;
    }
    match existing {
        Some(existing) => !has_real_metadata_timestamp(existing),
        None => true,
    }
}

/// Persist all public relay lists to the localStorage mirror.
///
/// Reads the current signal state via `.peek()` (non-subscribing) and writes it
/// to per-pubkey keys. Synchronous — safe to call after any batch of signal
/// writes. The NIP-51 private lists (indexer/proxy/trusted) are mirrored as
/// decrypted URL lists; the broadcast mirror holds only the Nostr kind-10088
/// portion and is written at apply/publish time via [`persist_list_mirror`].
pub fn persist_public_relay_lists() {
    let Ok(pubkey) = crate::stores::nostr_client::get_cached_pubkey() else {
        return;
    };
    if let Some(metadata) = USER_RELAY_METADATA.peek().as_ref() {
        let existing = load_metadata(&pubkey);
        if should_persist_metadata(metadata, existing.as_ref()) {
            let _ = storage::set(&metadata_key(&pubkey), metadata);
        }
    }
    if super::nip65::is_search_relays_user_configured() {
        let search = SEARCH_RELAYS.peek().clone();
        let _ = storage::set(&list_key(&pubkey, "search"), &search);
    } else {
        // Persist an explicit empty list (overwriting any stale custom mirror)
        // so `load_list` returns `Some(vec![])` on reload — suppressing Tier-2
        // DB resurrection while keeping `is_search_relays_user_configured() == false`.
        let empty: Vec<String> = Vec::new();
        let _ = storage::set(&list_key(&pubkey, "search"), &empty);
    }
    let blocked = BLOCKED_RELAYS.peek().clone();
    let _ = storage::set(&list_key(&pubkey, "blocked"), &blocked);
    let outbox = OUTBOX_RELAYS.peek().clone();
    let _ = storage::set(&list_key(&pubkey, "outbox"), &outbox);
    if super::nip65::is_favorite_relays_user_configured() {
        let favorites = FAVORITE_RELAYS.peek().clone();
        let _ = storage::set(&list_key(&pubkey, "favorites"), &favorites);
    } else {
        // Persist an explicit empty list (overwriting any stale custom mirror)
        // so `load_list` returns `Some(vec![])` on reload — suppressing Tier-2
        // DB resurrection while keeping `is_favorite_relays_user_configured() == false`.
        let empty: Vec<String> = Vec::new();
        let _ = storage::set(&list_key(&pubkey, "favorites"), &empty);
    }
    let indexer = INDEXER_RELAYS.peek().clone();
    let _ = storage::set(&list_key(&pubkey, "indexer"), &indexer);
    let proxy = PROXY_RELAYS.peek().clone();
    let _ = storage::set(&list_key(&pubkey, "proxy"), &proxy);
    let trusted = TRUSTED_RELAYS.peek().clone();
    let _ = storage::set(&list_key(&pubkey, "trusted"), &trusted);
}

/// Persist a single list mirror under `nostr.blue/relays/{pubkey}/{name}`.
///
/// Used for lists whose mirrored value differs from the signal (the broadcast
/// signal is a union, but only the Nostr portion belongs in the mirror).
pub fn persist_list_mirror(pubkey: &PublicKey, name: &str, urls: &[String]) {
    let _ = storage::set(&list_key(pubkey, name), &urls.to_vec());
}

// ---------------------------------------------------------------------------
// Mirror load (tier 1)
// ---------------------------------------------------------------------------

fn load_metadata(pk: &PublicKey) -> Option<RelayListMetadata> {
    storage::get::<RelayListMetadata>(&metadata_key(pk)).ok()
}

/// Load a persisted relay list mirror, distinguishing:
/// - `None`: key has never been saved (or was deleted) → caller may fall back to Tier-2 SDK DB.
/// - `Some(vec![])`: list was explicitly cleared → suppresses Tier-2 SDK DB resurrection.
/// - `Some(non_empty)`: mirrored list wins over Tier-2 SDK DB.
fn load_list(pk: &PublicKey, name: &str) -> Option<Vec<String>> {
    storage::get::<Vec<String>>(&list_key(pk, name)).ok()
}

// ---------------------------------------------------------------------------
// SDK DB load (tier 2 — supplemental)
// ---------------------------------------------------------------------------

/// Select the newest kind 10002 / 10050 events from a database query result.
///
/// `database().query()` ordering is not a documented newest-first guarantee
/// across backends (IndexedDB vs NDB), so fold explicitly instead of taking
/// the last iteration: newest `created_at` wins, and same-second ties break
/// on the smaller event id — matching the SDK's `Ord for Event` (descending
/// `created_at`, then ascending id), i.e. exactly the event
/// `Events::into_iter().next()` would yield.
fn newest_relay_list_events(
    events: Vec<nostr::event::Event>,
) -> (Option<nostr::event::Event>, Option<nostr::event::Event>) {
    let mut best_10002: Option<nostr::event::Event> = None;
    let mut best_10050: Option<nostr::event::Event> = None;
    for event in events {
        let slot = match event.kind.as_u16() {
            10002 => &mut best_10002,
            10050 => &mut best_10050,
            _ => continue,
        };
        let replace = slot.as_ref().is_none_or(|current| event < *current);
        if replace {
            *slot = Some(event);
        }
    }
    (best_10002, best_10050)
}

/// Query the user's kind 10002 + 10050 from the SDK local DB and assemble a
/// `RelayListMetadata`. Reuses nostr.blue's existing parsers
/// (`parse_relay_list_event` / `parse_dm_relay_list`) so ws→wss upgrade and
/// marker semantics stay consistent.
async fn collect_metadata_from_db(client: &Client, pubkey: &PublicKey) -> Option<RelayListMetadata> {
    let filter = Filter::new()
        .author(*pubkey)
        .kinds(vec![Kind::RelayList, Kind::from(10050)])
        .limit(10);
    let events = client.database().query(filter).await.ok()?;
    let (best_10002, best_10050) = newest_relay_list_events(events.into_iter().collect());
    let relays = best_10002
        .as_ref()
        .map(parse_relay_list_event)
        .filter(|parsed| !parsed.is_empty())
        .unwrap_or_default();
    let dm_relays = best_10050
        .as_ref()
        .map(parse_dm_relay_list)
        .filter(|parsed| !parsed.is_empty())
        .unwrap_or_default();
    let updated_at = best_10002
        .as_ref()
        .map(|event| event.created_at.as_secs())
        .unwrap_or(0);
    let dm_relays_updated_at = best_10050
        .as_ref()
        .map(|event| event.created_at.as_secs())
        .unwrap_or(0);
    if relays.is_empty() && dm_relays.is_empty() {
        None
    } else {
        Some(RelayListMetadata {
            relays,
            dm_relays,
            updated_at,
            dm_relays_updated_at,
        })
    }
}

/// Query a single NIP-51 relay-list kind from the SDK DB.
/// All four kinds (10006/10007/10012/10013) use `["relay", "url"]` tags.
///
/// Folds newest-wins (SDK `Ord for Event` semantics) rather than taking the
/// first iteration — the module documents `database().query()` ordering as
/// not a guarantee we rely on anywhere else, so we don't here either (the
/// current `Events` collection iterates newest-first by construction, but
/// this keeps the file self-consistent if that ever changes).
async fn collect_list_from_db(client: &Client, pubkey: &PublicKey, kind: Kind) -> Vec<String> {
    let filter = Filter::new().author(*pubkey).kind(kind).limit(10);
    let Ok(events) = client.database().query(filter).await else {
        return Vec::new();
    };
    let newest = events
        .into_iter()
        .fold(None::<nostr::event::Event>, |best, event| match best {
            // SDK Ord: `a < b` ⇒ a is newer. Keep the current best when it
            // is newer than the incoming event; otherwise take the event.
            Some(current) if current < event => Some(current),
            _ => Some(event),
        });
    newest
        .as_ref()
        .map(extract_relay_tag_urls)
        .unwrap_or_default()
}

fn extract_relay_tag_urls(event: &nostr::event::Event) -> Vec<String> {
    event
        .tags
        .iter()
        .filter_map(|tag| {
            if tag.kind() == "relay" {
                tag.content().map(|s| s.to_string())
            } else {
                None
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Seeder
// ---------------------------------------------------------------------------

/// Relay-list data collected from disk (mirror + SDK DB), ready to be written
/// to signals synchronously.
#[derive(Default)]
pub struct SeededRelays {
    pub metadata: Option<RelayListMetadata>,
    pub search: Vec<String>,
    pub blocked: Vec<String>,
    pub outbox: Vec<String>,
    pub favorites: Vec<String>,
    /// NIP-51 private lists (decrypted mirrors; no tier-2 DB component —
    /// their `.content` is ciphertext that would need a signer at boot).
    pub indexer: Vec<String>,
    pub proxy: Vec<String>,
    pub trusted: Vec<String>,
    /// Nostr kind-10088 portion of the broadcast set (unions with the local
    /// list at seed time).
    pub broadcast: Vec<String>,
    /// `true` when `search` came from an actual signed kind-10007 event in
    /// Tier-2 SDK DB rather than a localStorage mirror (so an explicitly
    /// published kind-10007 matching defaults is still honored).
    pub search_from_db: bool,
    /// `true` when `favorites` came from an actual signed kind-10012 event in
    /// Tier-2 SDK DB rather than a localStorage mirror.
    pub favorites_from_db: bool,
}

/// Resolve a Tier-1 mirror (`Option<Vec<String>>`) against a Tier-2 DB list:
/// - `Some(vec![])` (explicitly cleared) suppresses Tier-2 DB resurrection.
/// - `Some(urls)` matching a stale pre-upgrade hardcoded default deletes the
///   stale mirror key and falls back to Tier-2 DB (if any explicit event exists).
/// - `Some(urls)` (custom user list) wins over Tier-2 DB.
/// - `None` (never saved) falls back to Tier-2 DB.
fn resolve_mirror_or_db_with_default_scrub(
    pk: &PublicKey,
    list_name: &str,
    mirror: Option<Vec<String>>,
    db: Vec<String>,
    is_stale_default: impl Fn(&[String]) -> bool,
) -> (Vec<String>, bool) {
    match mirror {
        Some(urls) if urls.is_empty() => (Vec::new(), false),
        Some(urls) if is_stale_default(&urls) => {
            let _ = storage::delete(&list_key(pk, list_name));
            let from_db = !db.is_empty();
            (db, from_db)
        }
        Some(urls) => (urls, false),
        None => {
            let from_db = !db.is_empty();
            (db, from_db)
        }
    }
}

/// Collect relay lists from the localStorage mirror (tier 1) and SDK local DB
/// (tier 2). Prefers the mirror (durable against the 50k-cap DB eviction);
/// falls back to the DB ONLY when the mirror key has never been saved (`None`),
/// never when explicitly cleared (`Some(vec![])`).
///
/// **All `await`s live here.** Callers must not hold a `GlobalSignal::write()`
/// guard across this call.
pub async fn collect_relay_lists_from_disk(client: &Client, pubkey: PublicKey) -> SeededRelays {
    // Tier 1: localStorage mirror (sync I/O but logically part of the collect phase)
    let mirror_metadata = load_metadata(&pubkey);
    let mirror_search = load_list(&pubkey, "search");
    let mirror_blocked = load_list(&pubkey, "blocked");
    let mirror_outbox = load_list(&pubkey, "outbox");
    let mirror_favorites = load_list(&pubkey, "favorites");
    let mirror_indexer = load_list(&pubkey, "indexer");
    let mirror_proxy = load_list(&pubkey, "proxy");
    let mirror_trusted = load_list(&pubkey, "trusted");
    let mirror_broadcast = load_list(&pubkey, "broadcast");

    // Tier 2: SDK DB (supplemental — only queried to fill gaps the mirror misses)
    let db_metadata = collect_metadata_from_db(client, &pubkey).await;
    let db_search = collect_list_from_db(client, &pubkey, Kind::SearchRelays).await;
    let db_blocked = collect_list_from_db(client, &pubkey, Kind::BlockedRelays).await;
    let db_outbox = collect_list_from_db(client, &pubkey, Kind::Custom(10013)).await;
    let db_favorites = collect_list_from_db(client, &pubkey, Kind::Custom(10012)).await;

    let (search, search_from_db) = resolve_mirror_or_db_with_default_scrub(
        &pubkey,
        "search",
        mirror_search,
        db_search,
        |urls| {
            super::nip65::is_legacy_default_search_relays(urls)
                || super::nip65::is_default_search_relays(urls)
        },
    );
    let (favorites, favorites_from_db) = resolve_mirror_or_db_with_default_scrub(
        &pubkey,
        "favorites",
        mirror_favorites,
        db_favorites,
        super::nip65::is_default_favorite_relays,
    );

    // Prefer mirror (durable — including explicit empty `Some(vec![])`), fall back to DB only on `None`.
    SeededRelays {
        metadata: mirror_metadata.or(db_metadata),
        search,
        blocked: mirror_blocked.unwrap_or(db_blocked),
        outbox: mirror_outbox.unwrap_or(db_outbox),
        favorites,
        indexer: mirror_indexer.unwrap_or_default(),
        proxy: mirror_proxy.unwrap_or_default(),
        trusted: mirror_trusted.unwrap_or_default(),
        broadcast: mirror_broadcast.unwrap_or_default(),
        search_from_db,
        favorites_from_db,
    }
}

/// Add seeded user relays (kind 10002 + 10050) to the pool so they connect in
/// the first `connect()` wave. Skips relays that are in the blocked list.
pub async fn apply_seeded_relays_to_pool(client: Arc<Client>, seeded: &SeededRelays) {
    let Some(metadata) = &seeded.metadata else {
        return;
    };
    let blocked: Vec<String> = seeded
        .blocked
        .iter()
        .map(|b| b.trim_end_matches('/').to_string())
        .collect();
    for rc in &metadata.relays {
        let normalized = rc.url.trim_end_matches('/');
        if blocked.iter().any(|b| b == normalized) {
            log::info!("Skipping blocked seeded relay: {}", rc.url);
            continue;
        }
        if !crate::stores::relay::coverage::is_connectable_relay_url(&rc.url) {
            log::warn!(
                "Skipping unconnectable seeded relay (disk mirror, persistence seed): {}",
                rc.url
            );
            continue;
        }
        if let Ok(url) = RelayUrl::parse(&rc.url) {
            let caps = super::nip65::capabilities_for_relay_config(rc);
            match super::nip65::apply_relay_with_capabilities(&client, url, caps).await {
                Ok(added) => log::debug!(
                    "Seeded relay {} (new={}, read={}, write={})",
                    rc.url,
                    added,
                    rc.read,
                    rc.write
                ),
                Err(e) => log::debug!("Seeded relay {} skipped: {}", rc.url, e),
            }
        }
    }
    for dm_relay in &metadata.dm_relays {
        let normalized = dm_relay.trim_end_matches('/');
        if blocked.iter().any(|b| b == normalized) {
            log::info!("Skipping blocked seeded DM relay: {}", dm_relay);
            continue;
        }
        if !crate::stores::relay::coverage::is_connectable_relay_url(dm_relay) {
            log::warn!(
                "Skipping unconnectable seeded DM relay (disk mirror, persistence seed): {}",
                dm_relay
            );
            continue;
        }
        if let Ok(url) = RelayUrl::parse(dm_relay) {
            match super::nip65::add_dm_relay_isolated(&client, url).await {
                Ok(added) => log::debug!("Seeded DM relay {} (new={}, isolated=GOSSIP)", dm_relay, added),
                Err(e) => log::debug!("Seeded DM relay {} skipped: {}", dm_relay, e),
            }
        }
    }
}

/// Write seeded data to the global signals synchronously.
///
/// **No `await`s here** — all signal writes happen in a burst to avoid holding
/// a `WritableRef` across a yield point (Dioxus `BorrowMutError` panic risk).
///
/// Returns `true` if the user's relay metadata was seeded (caller flips
/// `USER_RELAYS_APPLIED` early in that case).
pub fn write_seeded_relay_lists_to_signals(seeded: &SeededRelays) -> bool {
    let mut metadata_seeded = false;
    if let Some(m) = &seeded.metadata {
        *USER_RELAY_METADATA.write() = Some(m.clone());
        metadata_seeded = true;
    }
    if !seeded.search.is_empty() {
        if !seeded.search_from_db
            && (super::nip65::is_legacy_default_search_relays(&seeded.search)
                || super::nip65::is_default_search_relays(&seeded.search))
        {
            // Upgrade uncustomized legacy/default mirrors without granting
            // Tier-1 NIP-42 AUTH auto-approval, and remove the stale mirror key.
            *SEARCH_RELAYS.write() = super::nip65::default_search_relays();
            super::nip65::set_search_relays_user_configured(false);
            if let Ok(pk) = crate::stores::nostr_client::get_cached_pubkey() {
                let _ = storage::delete(&list_key(&pk, "search"));
            }
        } else {
            *SEARCH_RELAYS.write() = seeded.search.clone();
            super::nip65::set_search_relays_user_configured(true);
        }
    } else {
        super::nip65::set_search_relays_user_configured(false);
    }
    if !seeded.blocked.is_empty() {
        *BLOCKED_RELAYS.write() = seeded.blocked.clone();
    }
    if !seeded.outbox.is_empty() {
        *OUTBOX_RELAYS.write() = seeded.outbox.clone();
    }
    if !seeded.favorites.is_empty() {
        if !seeded.favorites_from_db && super::nip65::is_default_favorite_relays(&seeded.favorites) {
            // Treat pre-gating persisted default favorite mirrors as fallback
            // defaults (not user-configured) so they never bypass NIP-42 AUTH
            // gating on reload, and delete the stale default mirror key.
            super::nip65::set_favorite_relays_user_configured(false);
            *FAVORITE_RELAYS.write() = super::nip65::default_favorite_relays();
            if let Ok(pk) = crate::stores::nostr_client::get_cached_pubkey() {
                let _ = storage::delete(&list_key(&pk, "favorites"));
            }
        } else {
            super::nip65::set_favorite_relays_user_configured(true);
            *FAVORITE_RELAYS.write() = seeded.favorites.clone();
        }
    } else {
        super::nip65::set_favorite_relays_user_configured(false);
    }
    if !seeded.indexer.is_empty() {
        *INDEXER_RELAYS.write() = seeded.indexer.clone();
    }
    if !seeded.proxy.is_empty() {
        *PROXY_RELAYS.write() = seeded.proxy.clone();
    }
    if !seeded.trusted.is_empty() {
        *TRUSTED_RELAYS.write() = seeded.trusted.clone();
    }
    if !seeded.broadcast.is_empty() {
        // Effective broadcast set = local (browser) list ∪ Nostr kind-10088
        // list. The local portion was already loaded into the signal by
        // `init_local_relays_from_cache`; union in the mirrored Nostr part.
        let union = super::nip51_lists::merge_urls(
            BROADCAST_RELAYS.peek().clone(),
            seeded.broadcast.clone(),
        );
        *BROADCAST_RELAYS.write() = union;
    }
    // Synchronize the admission policy's AUTH/blocked mirrors immediately so
    // relays added right after seeding never face a stale logged-out mirror.
    crate::services::admission_policy::refresh_relay_mirrors();
    metadata_seeded
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{FinalizeEvent, IntoEventBuilder};

    #[test]
    fn test_extract_relay_tag_urls() {
        // Build a kind 10007 event with a relay tag using EventBuilder.
        let keys = nostr::key::Keys::generate();
        let url: nostr::types::url::RelayUrl = nostr::types::url::RelayUrl::parse("wss://relay.damus.io").unwrap();
        let event = nostr::nips::nip51::SearchRelays::new(vec![url])
            .into_event_builder()
            .finalize(&keys)
            .unwrap();
        let urls = extract_relay_tag_urls(&event);
        assert_eq!(urls, vec!["wss://relay.damus.io"]);
    }

    #[test]
    fn test_extract_relay_tag_urls_empty() {
        let keys = nostr::key::Keys::generate();
        let event = nostr::event::EventBuilder::new(nostr::event::Kind::TextNote, "")
            .finalize(&keys)
            .unwrap();
        let urls = extract_relay_tag_urls(&event);
        assert!(urls.is_empty());
    }

    #[test]
    fn test_key_namespacing() {
        let keys = nostr::key::Keys::generate();
        let pk = keys.public_key();
        let mk = metadata_key(&pk);
        let lk = list_key(&pk, "search");
        assert!(mk.starts_with("nostr.blue/relays/"));
        assert!(mk.ends_with("/metadata"));
        assert!(lk.ends_with("/search"));
        assert_ne!(mk, lk);
    }

    fn signed_relay_list(keys: &nostr::key::Keys, created_at: u64, url: &str) -> nostr::event::Event {
        let url: nostr::types::url::RelayUrl = nostr::types::url::RelayUrl::parse(url).unwrap();
        nostr::nips::nip65::RelayList::new(vec![(url, None)])
            .into_event_builder()
            .custom_created_at(nostr::types::time::Timestamp::from(created_at))
            .finalize(keys)
            .unwrap()
    }

    fn signed_dm_relay_list(keys: &nostr::key::Keys, created_at: u64, url: &str) -> nostr::event::Event {
        let tag = nostr::event::Tag::custom("relay", vec![url.to_string()]);
        nostr::event::EventBuilder::new(nostr::event::Kind::from(10050), "")
            .tag(tag)
            .custom_created_at(nostr::types::time::Timestamp::from(created_at))
            .finalize(keys)
            .unwrap()
    }

    #[test]
    fn test_newest_relay_list_events_prefers_newest_not_last() {
        let keys = nostr::key::Keys::generate();
        let older = signed_relay_list(&keys, 100, "wss://relay.old");
        let newer = signed_relay_list(&keys, 200, "wss://relay.new");
        let dm = signed_dm_relay_list(&keys, 300, "wss://dm.relay");
        // Iterate with the OLDER 10002 last — the fold must be newest-wins,
        // not last-iteration-wins.
        let (best_10002, best_10050) =
            newest_relay_list_events(vec![dm.clone(), newer.clone(), older]);
        assert_eq!(best_10002.unwrap().id, newer.id);
        assert_eq!(best_10050.unwrap().id, dm.id);
    }

    #[test]
    fn test_newest_relay_list_events_tie_breaks_on_smaller_id() {
        let keys = nostr::key::Keys::generate();
        let a = signed_relay_list(&keys, 100, "wss://a.relay");
        let b = signed_relay_list(&keys, 100, "wss://b.relay");
        let (smaller, larger) = if a.id < b.id { (a, b) } else { (b, a) };
        // Same created_at: the later-arriving larger-id event must NOT
        // displace the smaller-id winner (SDK `Ord for Event` semantics).
        let (best_10002, _) = newest_relay_list_events(vec![smaller.clone(), larger]);
        assert_eq!(best_10002.unwrap().id, smaller.id);
    }

    fn metadata_with(updated_at: u64) -> RelayListMetadata {
        RelayListMetadata {
            relays: vec![],
            dm_relays: vec![],
            updated_at,
            dm_relays_updated_at: 0,
        }
    }

    #[test]
    fn test_defaults_never_overwrite_real_mirror() {
        let real = metadata_with(1700000000);
        let defaults = metadata_with(0);
        // Real data always persists.
        assert!(should_persist_metadata(&real, None));
        assert!(should_persist_metadata(&real, Some(&defaults)));
        // Defaults may seed an empty/stale mirror but never clobber a real one.
        assert!(should_persist_metadata(&defaults, None));
        assert!(should_persist_metadata(&defaults, Some(&defaults)));
        assert!(!should_persist_metadata(&defaults, Some(&real)));

        // Kind-10050-only metadata (`updated_at == 0, dm_relays_updated_at > 0`)
        // is real data and must neither be skipped nor overwritten by defaults.
        let dm_only = RelayListMetadata {
            relays: vec![],
            dm_relays: vec!["wss://dm.example".to_string()],
            updated_at: 0,
            dm_relays_updated_at: 1_700_000_000,
        };
        assert!(should_persist_metadata(&dm_only, Some(&defaults)));
        assert!(!should_persist_metadata(&defaults, Some(&dm_only)));
    }

    #[test]
    fn test_resolve_mirror_or_db_with_default_scrub_pure() {
        let keys = nostr::key::Keys::generate();
        let pk = keys.public_key();

        // Never saved (None) falls back to Tier-2 DB.
        let (resolved, from_db) = resolve_mirror_or_db_with_default_scrub(
            &pk,
            "search",
            None,
            vec!["wss://db.search".to_string()],
            |_| false,
        );
        assert_eq!(resolved, vec!["wss://db.search".to_string()]);
        assert!(from_db);

        // Explicitly cleared (Some([])) suppresses Tier-2 DB resurrection.
        let (resolved, from_db) = resolve_mirror_or_db_with_default_scrub(
            &pk,
            "search",
            Some(Vec::new()),
            vec!["wss://db.search".to_string()],
            |_| false,
        );
        assert!(resolved.is_empty());
        assert!(!from_db);

        // Stale pre-gating default mirror scrubs to DB fallback.
        let stale_favs: Vec<String> = super::super::nip65::DEFAULT_FAVORITE_RELAYS
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (resolved, from_db) = resolve_mirror_or_db_with_default_scrub(
            &pk,
            "favorites",
            Some(stale_favs),
            Vec::new(),
            super::super::nip65::is_default_favorite_relays,
        );
        assert!(resolved.is_empty());
        assert!(!from_db);
    }

    #[cfg(feature = "native")]
    #[test]
    fn test_load_list_distinguishes_never_saved_from_explicitly_cleared() {
        let keys = nostr::key::Keys::generate();
        let pk = keys.public_key();
        let _ = storage::delete(&list_key(&pk, "search"));
        let _ = storage::delete(&list_key(&pk, "favorites"));

        // Never saved -> None (allows Tier-2 DB fallback).
        assert_eq!(load_list(&pk, "search"), None);
        let (resolved, from_db) = resolve_mirror_or_db_with_default_scrub(
            &pk,
            "search",
            load_list(&pk, "search"),
            vec!["wss://db.search".to_string()],
            |_| false,
        );
        assert_eq!(resolved, vec!["wss://db.search".to_string()]);
        assert!(from_db);

        // Explicitly cleared (`[]`) -> Some(vec![]) suppresses Tier-2 DB resurrection.
        let empty: Vec<String> = Vec::new();
        storage::set(&list_key(&pk, "search"), &empty).expect("set empty mirror");
        assert_eq!(load_list(&pk, "search"), Some(Vec::new()));
        let (resolved, from_db) = resolve_mirror_or_db_with_default_scrub(
            &pk,
            "search",
            load_list(&pk, "search"),
            vec!["wss://db.search".to_string()],
            |_| false,
        );
        assert!(
            resolved.is_empty(),
            "explicitly cleared mirror must suppress Tier-2 DB resurrection"
        );
        assert!(!from_db);

        // Stale pre-gating default mirror is deleted on load and falls back to DB.
        let stale_favs: Vec<String> = super::super::nip65::DEFAULT_FAVORITE_RELAYS
            .iter()
            .map(|s| s.to_string())
            .collect();
        storage::set(&list_key(&pk, "favorites"), &stale_favs).expect("set stale default favs");
        let (resolved, from_db) = resolve_mirror_or_db_with_default_scrub(
            &pk,
            "favorites",
            load_list(&pk, "favorites"),
            Vec::new(),
            super::super::nip65::is_default_favorite_relays,
        );
        assert!(resolved.is_empty());
        assert!(!from_db);
        assert_eq!(
            load_list(&pk, "favorites"),
            None,
            "stale default favorite mirror must be deleted from storage"
        );

        let _ = storage::delete(&list_key(&pk, "search"));
        let _ = storage::delete(&list_key(&pk, "favorites"));
    }

    #[cfg(feature = "native")]
    #[test]
    fn test_cleared_search_and_favorites_and_default_mirrors_never_enable_user_configured_auth() {
        use dioxus::prelude::*;
        let _lock = crate::stores::nostr_client::proxy_test_lock();
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus::core::ScopeId::ROOT, || {
            let keys = nostr::key::Keys::generate();
            let pk = keys.public_key();
            *crate::stores::auth_store::AUTH_STATE.write() = crate::stores::auth_store::AuthState {
                pubkey: Some(pk.to_hex()),
                is_authenticated: true,
                login_method: Some(crate::stores::auth_store::LoginMethod::PrivateKey),
            };
            *crate::stores::nostr_client::HAS_SIGNER.write() = true;

            // 1. Persist custom search + favorites, then clear them -> storage holds empty
            //    lists (no stale custom relays) and reload keeps user_configured == false.
            *SEARCH_RELAYS.write() = vec!["wss://custom.search".to_string()];
            super::super::nip65::set_search_relays_user_configured(true);
            *FAVORITE_RELAYS.write() = vec!["wss://custom.fav".to_string()];
            super::super::nip65::set_favorite_relays_user_configured(true);
            persist_public_relay_lists();
            assert_eq!(
                load_list(&pk, "search"),
                Some(vec!["wss://custom.search".to_string()])
            );
            assert_eq!(
                load_list(&pk, "favorites"),
                Some(vec!["wss://custom.fav".to_string()])
            );

            *SEARCH_RELAYS.write() = Vec::new();
            super::super::nip65::set_search_relays_user_configured(false);
            *FAVORITE_RELAYS.write() = Vec::new();
            super::super::nip65::set_favorite_relays_user_configured(false);
            persist_public_relay_lists();
            assert_eq!(load_list(&pk, "search"), Some(Vec::new()));
            assert_eq!(load_list(&pk, "favorites"), Some(Vec::new()));

            // 2. Pre-gating persisted default favorite & search mirrors must NOT set
            //    user_configured == true or Tier-1 auto-approve NIP-42 AUTH on reload.
            let seeded_defaults = SeededRelays {
                search: super::super::nip65::DEFAULT_SEARCH_RELAYS
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                favorites: super::super::nip65::DEFAULT_FAVORITE_RELAYS
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                ..Default::default()
            };
            write_seeded_relay_lists_to_signals(&seeded_defaults);
            assert!(
                !super::super::nip65::is_search_relays_user_configured(),
                "default search mirror must not mark search relays user-configured"
            );
            assert!(
                !super::super::nip65::is_favorite_relays_user_configured(),
                "default favorite mirror must not mark favorite relays user-configured"
            );
            for fav in super::super::nip65::DEFAULT_FAVORITE_RELAYS {
                let parsed = RelayUrl::parse(fav).unwrap();
                assert!(
                    !crate::services::admission_policy::is_tier1_auto_approved(&parsed),
                    "default favorite relay {fav} must NOT bypass NIP-42 AUTH gating"
                );
            }

            // Cleanup storage & signals.
            for name in [
                "search",
                "blocked",
                "outbox",
                "favorites",
                "indexer",
                "proxy",
                "trusted",
            ] {
                let _ = storage::delete(&list_key(&pk, name));
            }
            *SEARCH_RELAYS.write() = Vec::new();
            *FAVORITE_RELAYS.write() = Vec::new();
            *crate::stores::nostr_client::HAS_SIGNER.write() = false;
            *crate::stores::auth_store::AUTH_STATE.write() = Default::default();
            crate::services::admission_policy::refresh_relay_mirrors();
        });
    }
}
