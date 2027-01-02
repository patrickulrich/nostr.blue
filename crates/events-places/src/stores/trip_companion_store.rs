//! Encrypted Trip Companion Store (`TripScratchpad` + `TravelPassport` + Place Check-Ins)
//!
//! - Private Trip Packing, Visited Checkoffs & Budget Notes (`kind 30078`, hashed `d` tag)
//! - Private Travel Scratch Map Passport (`kind 30078`, `d="nostr.blue/travel-passport"`)
//! - Public Place Check-Ins & "I Paid With Bitcoin Here" (`kind 1` with `#checkin` / `#spent-sats`)
//! - Encrypted blobs route strictly to `kind 10013` Private Outbox relays when configured
//!   and keep a per-account local offline mirror in `platform::storage`.

use crate::platform::storage;
use crate::platform::timestamp::now_secs;
use crate::stores::auth_store;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client;
use crate::stores::publish_queue;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::relay;
use dioxus::prelude::*;
use nostr::event::{EventBuilder, Kind, Tag};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostr::nips::nip01::{Coordinate, Nip01Tag};
use nostrblue_protocol::places::{
    trip_scratchpad_d_tag, trip_scratchpad_d_tag_keyed, PassportVisit, Point, TravelPassport,
    TripPackingItem, TripScratchpad,
    TRAVEL_PASSPORT_D_TAG,
};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

const KIND_APP_DATA: u16 = 30078;

/// O(1) reactive store of decrypted Trip Board scratchpads keyed by `board_a_tag`.
pub static TRIP_SCRATCHPADS: GlobalEntityStore<String, TripScratchpad> =
    Global::new(|| EntityMap::new(128));

/// Reactive per-board verified hydration markers keyed by `board_a_tag`.
pub static TRIP_SCRATCHPAD_HYDRATED: GlobalEntityStore<String, bool> =
    Global::new(|| EntityMap::new(128));

/// Reactive Travel Scratch Map Passport for the active account.
pub static TRAVEL_PASSPORT: GlobalSignal<TravelPassport> = GlobalSignal::new(TravelPassport::default);

/// Whether the active user's Travel Passport completed verified remote hydration.
pub static TRAVEL_PASSPORT_HYDRATED: GlobalSignal<bool> = GlobalSignal::new(|| false);

static TRIP_SCRATCHPAD_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));
static TRAVEL_PASSPORT_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));
static HYDRATED_SCRATCHPADS: LazyLock<Mutex<(u64, HashSet<String>)>> =
    LazyLock::new(|| Mutex::new((0, HashSet::new())));
static TRAVEL_PASSPORT_HYDRATED_GEN: AtomicU64 = AtomicU64::new(0);

pub fn clear_trip_companion_state() {
    {
        let mut h = HYDRATED_SCRATCHPADS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        h.0 = 0;
        h.1.clear();
    }
    TRAVEL_PASSPORT_HYDRATED_GEN.store(0, Ordering::Release);
    if dioxus::core::Runtime::try_current().is_some() {
        TRIP_SCRATCHPADS.resolve().clear_entries();
        TRIP_SCRATCHPAD_HYDRATED.resolve().clear_entries();
        *TRAVEL_PASSPORT.write() = TravelPassport::default();
        *TRAVEL_PASSPORT_HYDRATED.write() = false;
    }
}

/// Read a Trip Board's scratchpad reactively (O(1)).
pub fn get_trip_scratchpad_tracked(board_a_tag: &str) -> TripScratchpad {
    if dioxus::core::Runtime::try_current().is_none() {
        return TripScratchpad::new(board_a_tag.to_string(), 0);
    }
    TRIP_SCRATCHPADS
        .resolve()
        .get_tracked(board_a_tag)
        .unwrap_or_else(|| TripScratchpad::new(board_a_tag.to_string(), 0))
}

/// Reactive check whether `board_a_tag`'s encrypted scratchpad has completed verified remote hydration.
pub fn is_trip_scratchpad_hydrated_tracked(board_a_tag: &str) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    TRIP_SCRATCHPAD_HYDRATED
        .resolve()
        .get_tracked(board_a_tag)
        .unwrap_or(false)
}

fn is_board_hydrated_for_gen(board_a_tag: &str, generation: u64) -> bool {
    let h = HYDRATED_SCRATCHPADS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    h.0 == generation && h.1.contains(board_a_tag)
}

fn mark_board_hydrated_for_gen(board_a_tag: &str, generation: u64) {
    let mut h = HYDRATED_SCRATCHPADS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if h.0 != generation {
        h.0 = generation;
        h.1.clear();
    }
    h.1.insert(board_a_tag.to_string());
    drop(h);
    if dioxus::core::Runtime::try_current().is_some() {
        TRIP_SCRATCHPAD_HYDRATED
            .resolve()
            .insert_entry(board_a_tag.to_string(), true);
    }
}

const TRIP_SCRATCHPAD_ACCOUNT_DOMAIN: &str = "nostr.blue/trip-pad-account-v1";

/// Derive a deterministic, account-scoped NIP-78 `d`-tag from the canonical
/// Trip Board coordinate and normalized account pubkey so private trip
/// scratchpads sync reliably across devices without a device-local random salt.
pub fn deterministic_trip_scratchpad_d_tag(board_a_tag: &str, pubkey_hex: &str) -> String {
    let canonical_board = board_a_tag.trim();
    let canonical_pk = pubkey_hex.trim().to_ascii_lowercase();
    let key_material = format!("{TRIP_SCRATCHPAD_ACCOUNT_DOMAIN}:{canonical_pk}");
    trip_scratchpad_d_tag_keyed(canonical_board, key_material.as_bytes())
}

/// Read-only lookup for any legacy device-local random salt written by earlier
/// builds, used strictly as a backward-compatible read fallback during sync.
fn legacy_salted_d_tag_if_present(board_a_tag: &str, pubkey_hex: &str) -> Option<String> {
    let salt_key = format!("nostrblue_trip_pad_salt_v2:{pubkey_hex}");
    let hex_salt = storage::get::<String>(&salt_key).ok()?;
    let bytes = hex::decode(&hex_salt).ok()?;
    if bytes.len() != 32 {
        return None;
    }
    Some(trip_scratchpad_d_tag_keyed(board_a_tag, &bytes))
}

async fn ensure_trip_scratchpad_hydrated_locked(
    board_a_tag: &str,
    generation: u64,
) -> Result<TripScratchpad, String> {
    if is_board_hydrated_for_gen(board_a_tag, generation) {
        let existing = if dioxus::core::Runtime::try_current().is_some() {
            TRIP_SCRATCHPADS
                .resolve()
                .peek_entry(board_a_tag)
                .unwrap_or_else(|| TripScratchpad::new(board_a_tag.to_string(), 0))
        } else {
            TripScratchpad::new(board_a_tag.to_string(), 0)
        };
        return Ok(existing);
    }

    let pubkey_hex = auth_store::get_pubkey()
        .ok_or_else(|| "Sign in to sync trip companion notes.".to_string())?;
    let d_tag = deterministic_trip_scratchpad_d_tag(board_a_tag, &pubkey_hex);
    let legacy_d_tag = trip_scratchpad_d_tag(board_a_tag);
    let legacy_salted_d_tag = legacy_salted_d_tag_if_present(board_a_tag, &pubkey_hex);
    let local_key = format!("nostrblue_trip_pad_v1:{pubkey_hex}:{d_tag}");
    let legacy_local_key = format!("nostrblue_trip_pad_v1:{pubkey_hex}:{legacy_d_tag}");
    let legacy_salted_local_key = legacy_salted_d_tag
        .as_deref()
        .map(|tag| format!("nostrblue_trip_pad_v1:{pubkey_hex}:{tag}"));
    let mut best = storage::get::<TripScratchpad>(&local_key)
        .or_else(|_| {
            legacy_salted_local_key
                .as_deref()
                .ok_or_else(|| "no legacy salted key".to_string())
                .and_then(storage::get::<TripScratchpad>)
        })
        .or_else(|_| storage::get::<TripScratchpad>(&legacy_local_key))
        .unwrap_or_else(|_| TripScratchpad::new(board_a_tag.to_string(), 0));

    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Signer is not attached yet.".to_string());
    }
    let pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let mut identifiers = vec![d_tag.clone(), legacy_d_tag];
    if let Some(salted) = legacy_salted_d_tag
        && !identifiers.contains(&salted)
    {
        identifiers.push(salted);
    }
    let filter = Filter::new()
        .author(pk)
        .kind(Kind::Custom(KIND_APP_DATA))
        .identifiers(identifiers)
        .limit(6);
    let events = nostr_client::fetch_private_outbox_events_verified(
        filter,
        "trip_companion_store::load_trip_scratchpad",
    )
    .await?;
    if !auth_store::session_current(generation) {
        return Err("Account session changed during trip scratchpad sync.".to_string());
    }
    if let Some(newest) = events
        .iter()
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
    {
        let signer = crate::stores::signer::get_signer()
            .ok_or("Signer not initialized")?
            .as_nostr_signer();
        let json = signer
            .nip44_decrypt(&pk, &newest.content)
            .await
            .map_err(|e| format!("Failed to decrypt trip scratchpad: {e}"))?;
        let remote = serde_json::from_str::<TripScratchpad>(&json)
            .map_err(|e| format!("Failed to parse trip scratchpad: {e}"))?;
        if !auth_store::session_current(generation) {
            return Err("Account session changed during trip scratchpad sync.".to_string());
        }
        if remote.updated_at >= best.updated_at {
            best = remote;
            let _ = storage::set(&local_key, &best);
        }
    }

    if dioxus::core::Runtime::try_current().is_some() {
        TRIP_SCRATCHPADS
            .resolve()
            .insert_entry(board_a_tag.to_string(), best.clone());
    }
    mark_board_hydrated_for_gen(board_a_tag, generation);
    Ok(best)
}

/// Load a Trip Board's encrypted scratchpad from local mirror + relays (symmetrically querying `10013` Private Outbox).
pub async fn load_trip_scratchpad(board_a_tag: &str) -> TripScratchpad {
    let generation = auth_store::session_generation();
    let _guard = TRIP_SCRATCHPAD_LOCK.lock().await;
    match ensure_trip_scratchpad_hydrated_locked(board_a_tag, generation).await {
        Ok(pad) => pad,
        Err(e) => {
            log::warn!("Trip scratchpad hydration failed for {board_a_tag} (fail-closed): {e}");
            if dioxus::core::Runtime::try_current().is_some() {
                TRIP_SCRATCHPADS
                    .resolve()
                    .peek_entry(board_a_tag)
                    .unwrap_or_else(|| TripScratchpad::new(board_a_tag.to_string(), 0))
            } else {
                TripScratchpad::new(board_a_tag.to_string(), 0)
            }
        }
    }
}

async fn persist_trip_scratchpad_locked(
    mut pad: TripScratchpad,
    generation: u64,
) -> Result<TripScratchpad, String> {
    if pad.is_read_only_future_schema() {
        return Err("Scratchpad uses a newer schema version (read-only).".to_string());
    }
    if !auth_store::session_current(generation) {
        return Err("Account session changed before saving scratchpad.".to_string());
    }
    pad.updated_at = now_secs();

    if dioxus::core::Runtime::try_current().is_some() {
        TRIP_SCRATCHPADS
            .resolve()
            .insert_entry(pad.board.clone(), pad.clone());
    }

    let Some(pubkey_hex) = auth_store::get_pubkey() else {
        return Ok(pad);
    };
    let d_tag = deterministic_trip_scratchpad_d_tag(&pad.board, &pubkey_hex);
    let local_key = format!("nostrblue_trip_pad_v1:{pubkey_hex}:{d_tag}");
    let _ = storage::set(&local_key, &pad);

    if !*nostr_client::HAS_SIGNER.peek() {
        return Ok(pad);
    }
    let pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let json = serde_json::to_string(&pad).map_err(|e| format!("Serialize error: {e}"))?;
    let signer = crate::stores::signer::get_signer()
        .ok_or("Signer not initialized")?
        .as_nostr_signer();
    let ciphertext = signer
        .nip44_encrypt(&pk, &json)
        .await
        .map_err(|e| format!("Encrypt error: {e}"))?;
    if !auth_store::session_current(generation) {
        return Err("Account session changed before publishing scratchpad.".to_string());
    }

    let builder = EventBuilder::new(Kind::Custom(KIND_APP_DATA), ciphertext).tags([
        Tag::identifier(&d_tag),
        Tag::custom("alt", vec!["Encrypted trip companion notes".to_string()]),
    ]);
    let outbox = relay::nip65::OUTBOX_RELAYS.peek().clone();
    if !outbox.is_empty() {
        publish_queue::enqueue_builder_targeted(
            builder,
            QueueEventType::Other("trip-notes".to_string()),
            outbox,
        )
        .await?;
    } else {
        publish_queue::enqueue_builder(builder, QueueEventType::Other("trip-notes".to_string()))
            .await?;
    }
    Ok(pad)
}

/// Toggle whether a pin `d_tag` has been visited on a Trip Board.
pub async fn toggle_pin_visited(board_a_tag: &str, pin_d_tag: &str) -> Result<TripScratchpad, String> {
    let generation = auth_store::session_generation();
    let _guard = TRIP_SCRATCHPAD_LOCK.lock().await;
    let mut pad = ensure_trip_scratchpad_hydrated_locked(board_a_tag, generation).await?;
    if pad.is_read_only_future_schema() {
        return Err("Scratchpad uses a newer schema version (read-only).".to_string());
    }
    if let Some(pos) = pad.visited_pins.iter().position(|d| d == pin_d_tag) {
        pad.visited_pins.remove(pos);
    } else {
        pad.visited_pins.push(pin_d_tag.to_string());
    }
    persist_trip_scratchpad_locked(pad, generation).await
}

/// Add a packing list item to a Trip Board's scratchpad.
pub async fn add_packing_item(board_a_tag: &str, text: String) -> Result<TripScratchpad, String> {
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        return Err("Item cannot be empty".to_string());
    }
    let generation = auth_store::session_generation();
    let _guard = TRIP_SCRATCHPAD_LOCK.lock().await;
    let mut pad = ensure_trip_scratchpad_hydrated_locked(board_a_tag, generation).await?;
    if pad.is_read_only_future_schema() {
        return Err("Scratchpad uses a newer schema version (read-only).".to_string());
    }
    pad.packing.push(TripPackingItem {
        id: crate::utils::generate_option_id(),
        text: trimmed,
        packed: false,
    });
    persist_trip_scratchpad_locked(pad, generation).await
}

/// Toggle packed state for a packing list item on a Trip Board's scratchpad.
pub async fn toggle_packing_item(
    board_a_tag: &str,
    item_id: &str,
) -> Result<TripScratchpad, String> {
    let generation = auth_store::session_generation();
    let _guard = TRIP_SCRATCHPAD_LOCK.lock().await;
    let mut pad = ensure_trip_scratchpad_hydrated_locked(board_a_tag, generation).await?;
    if pad.is_read_only_future_schema() {
        return Err("Scratchpad uses a newer schema version (read-only).".to_string());
    }
    if let Some(found) = pad.packing.iter_mut().find(|p| p.id == item_id) {
        found.packed = !found.packed;
    }
    persist_trip_scratchpad_locked(pad, generation).await
}

/// Remove a packing list item from a Trip Board's scratchpad.
pub async fn remove_packing_item(
    board_a_tag: &str,
    item_id: &str,
) -> Result<TripScratchpad, String> {
    let generation = auth_store::session_generation();
    let _guard = TRIP_SCRATCHPAD_LOCK.lock().await;
    let mut pad = ensure_trip_scratchpad_hydrated_locked(board_a_tag, generation).await?;
    if pad.is_read_only_future_schema() {
        return Err("Scratchpad uses a newer schema version (read-only).".to_string());
    }
    pad.packing.retain(|p| p.id != item_id);
    persist_trip_scratchpad_locked(pad, generation).await
}

/// Update private notes on a Trip Board's scratchpad without clobbering concurrent packing/visited edits.
pub async fn update_trip_notes(board_a_tag: &str, notes: String) -> Result<TripScratchpad, String> {
    let generation = auth_store::session_generation();
    let _guard = TRIP_SCRATCHPAD_LOCK.lock().await;
    let mut pad = ensure_trip_scratchpad_hydrated_locked(board_a_tag, generation).await?;
    if pad.is_read_only_future_schema() {
        return Err("Scratchpad uses a newer schema version (read-only).".to_string());
    }
    pad.notes = notes;
    persist_trip_scratchpad_locked(pad, generation).await
}

#[cfg_attr(not(feature = "places"), allow(dead_code))]
async fn ensure_travel_passport_hydrated_locked(generation: u64) -> Result<TravelPassport, String> {
    if TRAVEL_PASSPORT_HYDRATED_GEN.load(Ordering::Acquire) == generation {
        return Ok(TRAVEL_PASSPORT.peek().clone());
    }
    let pubkey_hex = auth_store::get_pubkey()
        .ok_or_else(|| "Sign in to sync Travel Passport.".to_string())?;
    let local_key = format!("nostrblue_travel_passport_v1:{pubkey_hex}");
    let mut best = storage::get::<TravelPassport>(&local_key).unwrap_or_default();

    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Signer is not attached yet.".to_string());
    }
    let pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let filter = Filter::new()
        .author(pk)
        .kind(Kind::Custom(KIND_APP_DATA))
        .identifier(TRAVEL_PASSPORT_D_TAG)
        .limit(3);
    let events = nostr_client::fetch_private_outbox_events_verified(
        filter,
        "trip_companion_store::load_travel_passport",
    )
    .await?;
    if !auth_store::session_current(generation) {
        return Err("Account session changed during Travel Passport sync.".to_string());
    }
    if let Some(newest) = events
        .iter()
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
    {
        let signer = crate::stores::signer::get_signer()
            .ok_or("Signer not initialized")?
            .as_nostr_signer();
        let json = signer
            .nip44_decrypt(&pk, &newest.content)
            .await
            .map_err(|e| format!("Failed to decrypt Travel Passport: {e}"))?;
        let remote = serde_json::from_str::<TravelPassport>(&json)
            .map_err(|e| format!("Failed to parse Travel Passport: {e}"))?;
        if !auth_store::session_current(generation) {
            return Err("Account session changed during Travel Passport sync.".to_string());
        }
        if remote.updated_at >= best.updated_at {
            best = remote;
            let _ = storage::set(&local_key, &best);
        }
    }
    if dioxus::core::Runtime::try_current().is_some() {
        *TRAVEL_PASSPORT.write() = best.clone();
        *TRAVEL_PASSPORT_HYDRATED.write() = true;
    }
    TRAVEL_PASSPORT_HYDRATED_GEN.store(generation, Ordering::Release);
    Ok(best)
}

/// Load the user's private Travel Scratch Map Passport (`kind 30078`).
#[cfg_attr(not(feature = "places"), allow(dead_code))]
pub async fn load_travel_passport() -> TravelPassport {
    let generation = auth_store::session_generation();
    let _guard = TRAVEL_PASSPORT_LOCK.lock().await;
    match ensure_travel_passport_hydrated_locked(generation).await {
        Ok(passport) => passport,
        Err(e) => {
            log::warn!("Travel Passport hydration failed (fail-closed): {e}");
            TRAVEL_PASSPORT.peek().clone()
        }
    }
}

/// Record a visit in the user's encrypted Travel Passport.
#[cfg_attr(not(feature = "places"), allow(dead_code))]
pub async fn record_passport_visit(visit: PassportVisit) -> Result<(), String> {
    let generation = auth_store::session_generation();
    let _guard = TRAVEL_PASSPORT_LOCK.lock().await;
    let mut passport = ensure_travel_passport_hydrated_locked(generation).await?;
    if passport.is_read_only_future_schema() {
        return Err("Travel Passport uses a newer schema version (read-only).".to_string());
    }
    passport.visits.retain(|v| v.target != visit.target);
    passport.visits.insert(0, visit);
    passport.updated_at = now_secs();
    if !auth_store::session_current(generation) {
        return Err("Account session changed before saving Travel Passport.".to_string());
    }
    if dioxus::core::Runtime::try_current().is_some() {
        *TRAVEL_PASSPORT.write() = passport.clone();
    }
    let Some(pubkey_hex) = auth_store::get_pubkey() else {
        return Ok(());
    };
    let local_key = format!("nostrblue_travel_passport_v1:{pubkey_hex}");
    let _ = storage::set(&local_key, &passport);

    if !*nostr_client::HAS_SIGNER.peek() {
        return Ok(());
    }
    let pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let json = serde_json::to_string(&passport).map_err(|e| format!("Serialize error: {e}"))?;
    let signer = crate::stores::signer::get_signer()
        .ok_or("Signer not initialized")?
        .as_nostr_signer();
    let ciphertext = signer
        .nip44_encrypt(&pk, &json)
        .await
        .map_err(|e| format!("Encrypt error: {e}"))?;
    if !auth_store::session_current(generation) {
        return Err("Account session changed before publishing Travel Passport.".to_string());
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_APP_DATA), ciphertext).tags([
        Tag::identifier(TRAVEL_PASSPORT_D_TAG),
        Tag::custom("alt", vec!["Encrypted travel passport".to_string()]),
    ]);
    let outbox = relay::nip65::OUTBOX_RELAYS.peek().clone();
    if !outbox.is_empty() {
        publish_queue::enqueue_builder_targeted(
            builder,
            QueueEventType::Other("passport".to_string()),
            outbox,
        )
        .await?;
    } else {
        publish_queue::enqueue_builder(builder, QueueEventType::Other("passport".to_string()))
            .await?;
    }
    Ok(())
}

/// Publish a public Place Check-In (`kind 1`) with optional Bitcoin Circular Economy `#spent-sats` tag,
/// and also log the visit into the user's private Travel Passport.
#[cfg_attr(not(feature = "places"), allow(dead_code))]
pub async fn publish_place_checkin(
    place_coord: Option<&str>,
    osm_ref: Option<&str>,
    point: Point,
    place_name: &str,
    city: Option<String>,
    note: &str,
    paid_with_bitcoin: bool,
) -> Result<String, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in to publish a check-in.".to_string());
    }
    let mut tags = point.geo_tags();
    tags.push(Tag::hashtag("checkin"));
    if paid_with_bitcoin {
        tags.push(Tag::hashtag("spent-sats"));
        tags.push(Tag::hashtag("bitcoin"));
    }
    let target_key = if let Some(coord_str) = place_coord
        && let Ok(coord) = Coordinate::parse(coord_str)
    {
        tags.push(Tag::from(Nip01Tag::Coordinate {
            coordinate: coord,
            relay_hint: None,
        }));
        coord_str.to_string()
    } else if let Some(osm) = osm_ref {
        tags.push(Tag::custom("i", vec![osm.to_string()]));
        tags.push(Tag::custom("k", vec!["osm".to_string()]));
        osm.to_string()
    } else {
        format!("{:.5},{:.5}", point.lat, point.lon)
    };

    let body = if note.trim().is_empty() {
        if paid_with_bitcoin {
            format!("Checked in at {place_name} — paid with Bitcoin! #checkin #spent-sats")
        } else {
            format!("Checked in at {place_name} #checkin")
        }
    } else {
        format!("{}\n\n— at {place_name}", note.trim())
    };
    let builder = EventBuilder::new(Kind::TextNote, body).tags(tags);
    let ev = publish_queue::enqueue_builder(builder, QueueEventType::Note).await?;

    // Log privately to the user's encrypted Travel Passport (best-effort).
    let _ = record_passport_visit(PassportVisit {
        target: target_key,
        name: place_name.to_string(),
        lat: point.lat,
        lon: point.lon,
        city,
        country: None,
        paid_bitcoin: paid_with_bitcoin,
        visited_at: now_secs(),
    })
    .await;

    Ok(ev.id.to_hex())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_trip_scratchpad_d_tag_syncs_across_devices() {
        let board = "30003:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:tokyo-2026";
        let pk_lower = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let pk_upper = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
        let other_pk = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
        let other_board = "30003:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:osaka-2026";

        let tag_device_a = deterministic_trip_scratchpad_d_tag(board, pk_lower);
        let tag_device_b = deterministic_trip_scratchpad_d_tag(&format!("  {board}  "), pk_upper);

        assert!(tag_device_a.starts_with("nostr.blue/trip-notes/v2:"));
        assert_eq!(
            tag_device_a, tag_device_b,
            "fresh instances for the same account and trip coordinate must produce identical d-tags"
        );
        assert_ne!(
            tag_device_a,
            deterministic_trip_scratchpad_d_tag(board, other_pk),
            "different accounts must be isolated into distinct d-tags"
        );
        assert_ne!(
            tag_device_a,
            deterministic_trip_scratchpad_d_tag(other_board, pk_lower),
            "different trips must produce distinct d-tags"
        );
    }
}
