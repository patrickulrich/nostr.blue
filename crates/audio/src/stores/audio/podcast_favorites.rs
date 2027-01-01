//! Cross-app Podcasting 2.0 Favorites & Follows (`kind 10333`).
//!
//! Supports `medium="podcast"`, `medium="music"`, `medium="musicL"`,
//! `<podcast:publisher>` artist follows, public + NIP-44 private visibility,
//! and enforces all 5 anti-data-loss guards from
//! `nostrblue_protocol::audio::pc20_favorites`.

use crate::platform::timestamp::now_secs;
use crate::stores::{auth_store, nostr_client, publish_queue, relay, signer};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Client, Event, EventBuilder, Filter, FromBech32, Kind, PublicKey, Tag, Timestamp};
use nostrblue_protocol::audio::pc20_favorites::{
    assert_no_unintended_drop, check_shrink_guard, evaluate_quorum, next_monotonic_timestamp,
    parse_tags, serialize_outer_tags, serialize_payload_tags, LocalEventFloor, Pc20FavoriteItem,
    Pc20FavoritesDoc, Pc20Medium, Pc20Visibility, QuorumDecision, KIND_PC20_FAVORITES,
    QUORUM_RETRY_DELAYS_SECS,
};
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

pub const PC20_FLOOR_STORAGE_PREFIX: &str = "pc20_favorites_floor/";

#[derive(Clone, Debug, PartialEq, Store, Default)]
pub struct Pc20FavoritesState {
    pub doc: Pc20FavoritesDoc,
    pub loaded: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub latest_created_at: Option<u64>,
}

pub static PC20_FAVORITES: GlobalStore<Pc20FavoritesState> =
    Global::new(Pc20FavoritesState::default);

static MUTATION_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

fn mutation_lock() -> &'static tokio::sync::Mutex<()> {
    MUTATION_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn floor_key(pubkey_hex: &str) -> String {
    format!("{PC20_FLOOR_STORAGE_PREFIX}{pubkey_hex}")
}

fn load_local_floor(pubkey_hex: &str) -> Option<LocalEventFloor> {
    crate::platform::storage::get::<LocalEventFloor>(&floor_key(pubkey_hex)).ok()
}

fn save_local_floor(pubkey_hex: &str, floor: &LocalEventFloor) {
    if let Err(e) = crate::platform::storage::set(&floor_key(pubkey_hex), floor) {
        log::warn!("Failed to persist kind 10333 floor: {e}");
    }
}

fn resolve_pubkey() -> Result<PublicKey, String> {
    if let Ok(pk) = nostr_client::get_cached_pubkey() {
        return Ok(pk);
    }
    let pk_str = auth_store::get_pubkey().ok_or_else(|| "Not signed in".to_string())?;
    PublicKey::from_bech32(&pk_str)
        .or_else(|_| PublicKey::from_hex(&pk_str))
        .map_err(|e| format!("Invalid pubkey: {e}"))
}

async fn decode_event(event: &Event) -> Result<Pc20FavoritesDoc, String> {
    let raw_tags: Vec<Vec<String>> = event
        .tags
        .iter()
        .map(|t| t.as_slice().iter().map(|s| s.to_string()).collect())
        .collect();
    let outer = parse_tags(&raw_tags);
    if outer.visibility == Pc20Visibility::Private && !event.content.trim().is_empty() {
        let Some(active_signer) = signer::get_signer() else {
            return Err("Private favorites require an active signer to decrypt".to_string());
        };
        let pubkey = resolve_pubkey()?;
        let decrypted = active_signer
            .as_nostr_signer()
            .nip44_decrypt(&pubkey, &event.content)
            .await
            .map_err(|e| format!("Failed to decrypt private kind 10333 favorites: {e}"))?;
        let inner_tags: Vec<Vec<String>> = serde_json::from_str(&decrypted)
            .map_err(|e| format!("Invalid decrypted kind 10333 JSON payload: {e}"))?;
        let mut doc = parse_tags(&inner_tags);
        doc.visibility = Pc20Visibility::Private;
        // Preserve any non-visibility outer unknown tags too.
        for t in outer.unknown_tags {
            if !doc.unknown_tags.contains(&t) {
                doc.unknown_tags.push(t);
            }
        }
        return Ok(doc);
    }
    Ok(outer)
}

async fn connected_read_relay_count(client: &Client) -> usize {
    use nostr_sdk::relay::{RelayCapabilities, RelayStatus};
    client
        .relays()
        .with_capabilities(RelayCapabilities::READ)
        .await
        .values()
        .filter(|relay| relay.status() == RelayStatus::Connected)
        .count()
}

/// Fetch the user's `kind 10333` favorites from relays using Guard 1 (local
/// signed-event floor) and Guard 4 (quorum read + retry ladder `[2s, 8s, 20s]`).
pub async fn fetch_favorites() -> Result<Pc20FavoritesDoc, String> {
    if !auth_store::is_authenticated() {
        let mut state = PC20_FAVORITES.write();
        state.doc = Pc20FavoritesDoc::default();
        state.loading = false;
        state.loaded = true;
        return Ok(Pc20FavoritesDoc::default());
    }
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .cloned()
        .ok_or_else(|| "Client not initialized".to_string())?;
    let pubkey = resolve_pubkey()?;
    let pubkey_hex = pubkey.to_hex();
    let floor = load_local_floor(&pubkey_hex);

    struct Pc20LoadingGuard;
    impl Drop for Pc20LoadingGuard {
        fn drop(&mut self) {
            if dioxus::core::Runtime::try_current().is_some() {
                PC20_FAVORITES.write().loading = false;
            }
        }
    }

    {
        let mut state = PC20_FAVORITES.write();
        state.loading = true;
        state.error = None;
    }
    let _loading_guard = Pc20LoadingGuard;

    relay::wait_for_user_relays(Duration::from_secs(10), "kind 10333 favorites").await;
    nostr_client::ensure_relays_ready(&client).await;

    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::from(KIND_PC20_FAVORITES))
        .limit(10);

    let max_attempts = QUORUM_RETRY_DELAYS_SECS.len() + 1;
    let mut last_reason = String::new();

    for attempt in 0..max_attempts {
        if attempt > 0 {
            let delay_secs = QUORUM_RETRY_DELAYS_SECS[attempt - 1];
            log::info!(
                "[PC20] Retrying kind 10333 quorum read (attempt {attempt}/{}) in {delay_secs}s: {last_reason}",
                QUORUM_RETRY_DELAYS_SECS.len()
            );
            crate::platform::timer::sleep_ms((delay_secs * 1000) as u32).await;
        }

        let events = match nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Auto(vec![filter.clone()]),
            nostr_client::FetchProfile::Std,
        )
        .await
        {
            Ok(ev) => ev,
            Err(e) => {
                last_reason = format!("Fetch error: {e}");
                continue;
            }
        };

        let verified: Vec<Event> = events
            .into_iter()
            .filter(|ev| ev.pubkey == pubkey && ev.verify().is_ok())
            .collect();
        let connected = connected_read_relay_count(&client).await;
        let summaries: Vec<(u64, usize)> = verified
            .iter()
            .map(|ev| (ev.created_at.as_secs(), ev.tags.len()))
            .collect();

        match evaluate_quorum(connected, &summaries, floor.as_ref()) {
            QuorumDecision::AcceptedNewest(idx) => {
                let newest = &verified[idx];
                let doc = match decode_event(newest).await {
                    Ok(d) => d,
                    Err(e) => {
                        let mut state = PC20_FAVORITES.write();
                        state.loading = false;
                        state.error = Some(e.clone());
                        return Err(e);
                    }
                };
                let created_at = newest.created_at.as_secs();
                save_local_floor(
                    &pubkey_hex,
                    &LocalEventFloor {
                        created_at,
                        item_count: doc.items.len(),
                        event_id: Some(newest.id.to_hex()),
                    },
                );
                let mut state = PC20_FAVORITES.write();
                state.doc = doc.clone();
                state.latest_created_at = Some(created_at);
                state.loading = false;
                state.loaded = true;
                state.error = None;
                return Ok(doc);
            }
            QuorumDecision::ConfirmedEmpty => {
                let empty = Pc20FavoritesDoc::default();
                let mut state = PC20_FAVORITES.write();
                state.doc = empty.clone();
                state.latest_created_at = None;
                state.loading = false;
                state.loaded = true;
                state.error = None;
                return Ok(empty);
            }
            QuorumDecision::NeedsRetry(reason) => {
                last_reason = reason;
            }
        }
    }

    let err = format!(
        "Could not establish safe relay quorum for kind 10333 favorites: {last_reason}"
    );
    log::warn!("[PC20] {err}");
    {
        let mut state = PC20_FAVORITES.write();
        state.loading = false;
        state.error = Some(err.clone());
    }
    Err(err)
}

async fn mutate_and_publish(
    explicit_clear: bool,
    apply: impl FnOnce(&mut Pc20FavoritesDoc) -> (bool, Vec<Pc20FavoriteItem>),
) -> Result<Pc20FavoritesDoc, String> {
    if !auth_store::is_authenticated() || !*nostr_client::HAS_SIGNER.read() {
        return Err("Sign in with a signer to update favorites".to_string());
    }
    let _guard = mutation_lock().lock().await;
    let pubkey = resolve_pubkey()?;
    let pubkey_hex = pubkey.to_hex();

    // Always verify base from relays before mutating (Guard 1 + Guard 4).
    let base_doc = fetch_favorites().await?;
    let base_created_at = PC20_FAVORITES.peek().latest_created_at;
    let floor = load_local_floor(&pubkey_hex);

    let mut next_doc = base_doc.clone();
    let (changed, intentionally_removed) = apply(&mut next_doc);
    if !changed {
        return Ok(base_doc);
    }

    // Guard 2: Shrink guard (>=3 items & >50% shrink blocked unless explicit clear).
    check_shrink_guard(base_doc.items.len(), next_doc.items.len(), explicit_clear)
        .map_err(|e| e.to_string())?;

    // Guard 3: Pre-sign drop assertion.
    assert_no_unintended_drop(&base_doc.items, &next_doc.items, &intentionally_removed)
        .map_err(|e| e.to_string())?;

    // Guard 5: Monotonic timestamp.
    let ts = next_monotonic_timestamp(
        now_secs(),
        floor.as_ref().map(|f| f.created_at),
        base_created_at,
    );

    let outer_raw = serialize_outer_tags(&next_doc);
    let content = match next_doc.visibility {
        Pc20Visibility::Public => String::new(),
        Pc20Visibility::Private => {
            let payload_tags = serialize_payload_tags(&next_doc);
            let json = serde_json::to_string(&payload_tags)
                .map_err(|e| format!("Failed to serialize private favorites: {e}"))?;
            let active_signer = signer::get_signer()
                .ok_or_else(|| "No signer available for NIP-44 encryption".to_string())?;
            active_signer
                .as_nostr_signer()
                .nip44_encrypt(&pubkey, &json)
                .await
                .map_err(|e| format!("Failed to encrypt private favorites: {e}"))?
        }
    };

    let tags: Vec<Tag> = outer_raw
        .into_iter()
        .filter_map(|parts| {
            let (first, rest) = parts.split_first()?;
            Some(Tag::custom(first.as_str(), rest.iter().cloned()))
        })
        .collect();

    let builder = EventBuilder::new(Kind::from(KIND_PC20_FAVORITES), content)
        .custom_created_at(Timestamp::from(ts))
        .tags(tags);

    let signed = publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign kind 10333 favorites: {e}"))?;
    let event_id_hex = signed.id.to_hex();

    publish_queue::enqueue_and_await(
        signed,
        publish_queue::types::QueueEventType::Other("pc20-favorites".to_string()),
        None,
        HashMap::new(),
    )
    .await?;

    save_local_floor(
        &pubkey_hex,
        &LocalEventFloor {
            created_at: ts,
            item_count: next_doc.items.len(),
            event_id: Some(event_id_hex),
        },
    );

    {
        let mut state = PC20_FAVORITES.write();
        state.doc = next_doc.clone();
        state.latest_created_at = Some(ts);
        state.loaded = true;
        state.error = None;
    }

    Ok(next_doc)
}

pub fn is_favorite_feed(medium: Pc20Medium, feed_guid: &str) -> bool {
    PC20_FAVORITES.read().doc.contains_feed(medium, feed_guid)
}

pub fn favorite_feed_guids(medium: Pc20Medium) -> Vec<String> {
    PC20_FAVORITES.read().doc.feed_guids(medium)
}

pub async fn add_feed(medium: Pc20Medium, feed_guid: &str) -> Result<(), String> {
    let guid = feed_guid.trim().to_string();
    if guid.is_empty() {
        return Err("Missing feed GUID".to_string());
    }
    let item = Pc20FavoriteItem::Feed {
        medium,
        feed_guid: guid,
    };
    mutate_and_publish(false, move |doc| (doc.insert(item), Vec::new())).await?;
    Ok(())
}

/// Batch-add multiple feeds in a single kind-10333 read-modify-sign-publish cycle.
pub async fn add_feeds(medium: Pc20Medium, feed_guids: &[String]) -> Result<(), String> {
    let guids: Vec<String> = feed_guids
        .iter()
        .map(|g| g.trim().to_string())
        .filter(|g| !g.is_empty())
        .collect();
    if guids.is_empty() {
        return Ok(());
    }
    mutate_and_publish(false, move |doc| {
        let mut changed = false;
        for guid in guids {
            if doc.insert(Pc20FavoriteItem::Feed {
                medium,
                feed_guid: guid,
            }) {
                changed = true;
            }
        }
        (changed, Vec::new())
    })
    .await?;
    Ok(())
}

pub async fn remove_feed(medium: Pc20Medium, feed_guid: &str) -> Result<(), String> {
    let guid = feed_guid.trim().to_string();
    if guid.is_empty() {
        return Err("Missing feed GUID".to_string());
    }
    let item = Pc20FavoriteItem::Feed {
        medium,
        feed_guid: guid,
    };
    mutate_and_publish(false, move |doc| {
        let removed = doc.remove(&item);
        let intentionally = if removed { vec![item] } else { Vec::new() };
        (removed, intentionally)
    })
    .await?;
    Ok(())
}

#[allow(dead_code)]
pub async fn toggle_feed(medium: Pc20Medium, feed_guid: &str) -> Result<bool, String> {
    let currently = is_favorite_feed(medium, feed_guid);
    if currently {
        remove_feed(medium, feed_guid).await?;
        Ok(false)
    } else {
        add_feed(medium, feed_guid).await?;
        Ok(true)
    }
}

/// Reset account-scoped kind 10333 favorites state (logout).
pub fn reset() {
    *PC20_FAVORITES.write() = Pc20FavoritesState::default();
}
