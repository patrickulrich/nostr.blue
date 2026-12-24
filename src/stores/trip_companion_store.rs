//! Encrypted Trip Companion Store (`TripScratchpad` + `TravelPassport` + Place Check-Ins)
//!
//! - Private Trip Packing, Visited Checkoffs & Budget Notes (`kind 30078`, hashed `d` tag)
//! - Private Travel Scratch Map Passport (`kind 30078`, `d="nostr.blue/travel-passport"`)
//! - Public Place Check-Ins & "I Paid With Bitcoin Here" (`kind 1` with `#checkin` / `#spent-sats`)
//! - Encrypted blobs route strictly to `kind 10013` Private Outbox relays when configured
//!   and keep a per-account local offline mirror in `platform::storage`.

use crate::platform::storage;
use crate::platform::timestamp::now_secs;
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
    trip_scratchpad_d_tag, PassportVisit, Point, TravelPassport, TripPackingItem, TripScratchpad,
    TRAVEL_PASSPORT_D_TAG,
};
use std::time::Duration;

const KIND_APP_DATA: u16 = 30078;

/// O(1) reactive store of decrypted Trip Board scratchpads keyed by `board_a_tag`.
pub static TRIP_SCRATCHPADS: GlobalEntityStore<String, TripScratchpad> =
    Global::new(|| EntityMap::new(128));

/// Reactive Travel Scratch Map Passport for the active account.
pub static TRAVEL_PASSPORT: GlobalSignal<TravelPassport> = GlobalSignal::new(TravelPassport::default);

pub fn clear_trip_companion_state() {
    if dioxus::core::Runtime::try_current().is_some() {
        TRIP_SCRATCHPADS.resolve().clear_entries();
        *TRAVEL_PASSPORT.write() = TravelPassport::default();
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

/// Load a Trip Board's encrypted scratchpad from local mirror + relays.
pub async fn load_trip_scratchpad(board_a_tag: &str) -> TripScratchpad {
    let d_tag = trip_scratchpad_d_tag(board_a_tag);
    let Some(pubkey_hex) = crate::stores::auth_store::get_pubkey() else {
        return TripScratchpad::new(board_a_tag.to_string(), 0);
    };
    let local_key = format!("nostrblue_trip_pad_v1:{pubkey_hex}:{d_tag}");
    let mut best = storage::get::<TripScratchpad>(&local_key)
        .unwrap_or_else(|_| TripScratchpad::new(board_a_tag.to_string(), 0));

    if *nostr_client::HAS_SIGNER.peek()
        && let Ok(pk) = PublicKey::parse(&pubkey_hex)
    {
        let filter = Filter::new()
            .author(pk)
            .kind(Kind::Custom(KIND_APP_DATA))
            .identifier(&d_tag)
            .limit(3);
        if let Ok(events) = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(5)).await
            && let Some(newest) = events
                .iter()
                .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
            && let Some(signer) = crate::stores::signer::get_signer()
            && let Ok(json) = signer.as_nostr_signer().nip44_decrypt(&pk, &newest.content).await
            && let Ok(remote) = serde_json::from_str::<TripScratchpad>(&json)
            && remote.updated_at >= best.updated_at
        {
            best = remote;
            let _ = storage::set(&local_key, &best);
        }
    }

    if dioxus::core::Runtime::try_current().is_some() {
        TRIP_SCRATCHPADS
            .resolve()
            .insert_entry(board_a_tag.to_string(), best.clone());
    }
    best
}

/// Persist a Trip Board's scratchpad locally AND encrypted via NIP-44 `kind 30078` (hashed `d` tag).
pub async fn save_trip_scratchpad(mut pad: TripScratchpad) -> Result<(), String> {
    if pad.is_read_only_future_schema() {
        return Err("Scratchpad uses a newer schema version (read-only).".to_string());
    }
    pad.updated_at = now_secs();
    let d_tag = trip_scratchpad_d_tag(&pad.board);

    if dioxus::core::Runtime::try_current().is_some() {
        TRIP_SCRATCHPADS
            .resolve()
            .insert_entry(pad.board.clone(), pad.clone());
    }

    let Some(pubkey_hex) = crate::stores::auth_store::get_pubkey() else {
        return Ok(());
    };
    let local_key = format!("nostrblue_trip_pad_v1:{pubkey_hex}:{d_tag}");
    let _ = storage::set(&local_key, &pad);

    if !*nostr_client::HAS_SIGNER.peek() {
        return Ok(());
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
    Ok(())
}

/// Toggle whether a pin `d_tag` has been visited on a Trip Board.
pub async fn toggle_pin_visited(board_a_tag: &str, pin_d_tag: &str) -> Result<TripScratchpad, String> {
    let mut pad = if dioxus::core::Runtime::try_current().is_some() {
        TRIP_SCRATCHPADS
            .resolve()
            .peek_entry(board_a_tag)
            .unwrap_or_else(|| TripScratchpad::new(board_a_tag.to_string(), 0))
    } else {
        TripScratchpad::new(board_a_tag.to_string(), 0)
    };
    if let Some(pos) = pad.visited_pins.iter().position(|d| d == pin_d_tag) {
        pad.visited_pins.remove(pos);
    } else {
        pad.visited_pins.push(pin_d_tag.to_string());
    }
    save_trip_scratchpad(pad.clone()).await?;
    Ok(pad)
}

/// Add a packing list item to a Trip Board's scratchpad.
pub async fn add_packing_item(board_a_tag: &str, text: String) -> Result<TripScratchpad, String> {
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        return Err("Item cannot be empty".to_string());
    }
    let mut pad = TRIP_SCRATCHPADS
        .resolve()
        .peek_entry(board_a_tag)
        .unwrap_or_else(|| TripScratchpad::new(board_a_tag.to_string(), 0));
    pad.packing.push(TripPackingItem {
        id: crate::utils::generate_option_id(),
        text: trimmed,
        packed: false,
    });
    save_trip_scratchpad(pad.clone()).await?;
    Ok(pad)
}

/// Load the user's private Travel Scratch Map Passport (`kind 30078`).
#[cfg_attr(not(feature = "places"), allow(dead_code))]
pub async fn load_travel_passport() -> TravelPassport {
    let Some(pubkey_hex) = crate::stores::auth_store::get_pubkey() else {
        return TravelPassport::default();
    };
    let local_key = format!("nostrblue_travel_passport_v1:{pubkey_hex}");
    let mut best = storage::get::<TravelPassport>(&local_key).unwrap_or_default();

    if *nostr_client::HAS_SIGNER.peek()
        && let Ok(pk) = PublicKey::parse(&pubkey_hex)
    {
        let filter = Filter::new()
            .author(pk)
            .kind(Kind::Custom(KIND_APP_DATA))
            .identifier(TRAVEL_PASSPORT_D_TAG)
            .limit(3);
        if let Ok(events) = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(5)).await
            && let Some(newest) = events
                .iter()
                .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
            && let Some(signer) = crate::stores::signer::get_signer()
            && let Ok(json) = signer.as_nostr_signer().nip44_decrypt(&pk, &newest.content).await
            && let Ok(remote) = serde_json::from_str::<TravelPassport>(&json)
            && remote.updated_at >= best.updated_at
        {
            best = remote;
            let _ = storage::set(&local_key, &best);
        }
    }
    if dioxus::core::Runtime::try_current().is_some() {
        *TRAVEL_PASSPORT.write() = best.clone();
    }
    best
}

/// Record a visit in the user's encrypted Travel Passport.
#[cfg_attr(not(feature = "places"), allow(dead_code))]
pub async fn record_passport_visit(visit: PassportVisit) -> Result<(), String> {
    let mut passport = TRAVEL_PASSPORT.peek().clone();
    passport.visits.retain(|v| v.target != visit.target);
    passport.visits.insert(0, visit);
    passport.updated_at = now_secs();
    if dioxus::core::Runtime::try_current().is_some() {
        *TRAVEL_PASSPORT.write() = passport.clone();
    }
    let Some(pubkey_hex) = crate::stores::auth_store::get_pubkey() else {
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
