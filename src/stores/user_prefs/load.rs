//! Load the unified preference blobs.
//!
//! Phase 1 (dual-read): the unified blob is fetched first. If found on
//! relays, it is decrypted and applied to the existing per-store
//! GlobalSignals. If not found (the common case during Phase 1, before
//! Phase 2 starts writing the unified blob), the legacy per-store loaders
//! handle everything as before.
//!
//! The load function is added to `run_post_login_init`'s `futures::join!`
//! alongside the existing legacy loaders. Both run in parallel; when both
//! find data (after Phase 2 ships), they write consistent values because
//! both read from the same user's relays.

use std::time::Duration;

use dioxus::prelude::*;
use nostr::event::Kind;

use crate::stores::nostr_client::fetch_newest_with_quorum;
use crate::stores::relay::{wait_for_user_relays, USER_RELAYS_APPLIED};
use crate::stores::ui::sidebar_store::Nip78LoadState;
use crate::stores::user_prefs::apply::{check_and_lock, mark_applied, mark_failed, BlobSource};
use crate::stores::user_prefs::blob::UserPrefsBlob;
use crate::stores::user_prefs::mostro_blob::MostroPrefsBlob;
use crate::stores::user_prefs::PrefsBlob;

/// How long the loader waits for the user's NIP-65 relays to join the pool.
const RELAY_GATE: Duration = Duration::from_secs(5);
/// How long the fetch may run before it answers with what it has.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// Load one preference blob for the signed-in account.
///
/// Flow:
/// 1. Read the localStorage cache (instant UI).
/// 2. Wait for user relays (`wait_for_user_relays` gate).
/// 3. Fetch the slot's d-tag, newest version first
///    ([`fetch_newest_with_quorum`]).
/// 4. Decrypt + apply to the existing per-store GlobalSignals.
///
/// Returns `Ok(Some(blob))` when the blob was found and applied, and
/// `Ok(None)` when it was not found or could not be loaded — with one
/// exception: an event that was already applied earlier in this session
/// (by a live update) is not decrypted again, and the load state says
/// `Loaded` rather than `Failed`. Callers that branch on "was there a blob"
/// read the slot's load state, not just the returned value.
///
/// A load that finishes after logout must not apply to the next session's
/// signals: the session generation is checked after each await that precedes
/// a write.
pub async fn load_slot<B: PrefsBlob>() -> Result<Option<B>, String> {
    if !crate::stores::auth_store::is_authenticated() {
        return Ok(None);
    }
    let generation = crate::stores::auth_store::session_generation();
    let client = match crate::stores::nostr_client::get_client() {
        Some(c) => c,
        None => return Ok(None),
    };
    let pubkey = match crate::stores::nostr_client::get_cached_pubkey() {
        Ok(pk) => pk,
        Err(_) => return Ok(None),
    };
    let slot = B::SLOT;
    let cache_key = format!("{}{pubkey}", slot.cache_prefix);

    // Step 1: localStorage cache for instant UI.
    if let Ok(cached_json) = crate::platform::storage::get::<String>(&cache_key) {
        if let Ok(blob) = serde_json::from_str::<B>(&cached_json) {
            log::debug!("load {}: applying cached blob", slot.name);
            blob.apply(BlobSource::Cache);
        }
    }

    // Step 2: relay readiness gate.
    *slot.load_state.write() = Nip78LoadState::Loading;
    wait_for_user_relays(
        RELAY_GATE,
        &format!("user_prefs::load_{}_prefs", slot.name),
    )
    .await;

    // Step 3: fetch via quorum-EOSE.
    let filter = nostr::filter::Filter::new()
        .author(pubkey)
        .kind(Kind::from(30078))
        .identifier(slot.d_tag)
        .limit(1);
    let event = match fetch_newest_with_quorum(&client, filter, FETCH_TIMEOUT).await {
        Ok(Some(_)) if !crate::stores::auth_store::session_current(generation) => {
            log::info!("load {}: session changed during fetch, not applying", slot.name);
            return Ok(None);
        }
        Ok(Some(event)) => event,
        Ok(None) => {
            // Not on the user's relays. "User relays not applied" is a
            // `Failed` (the boot retry picks it up); anything else is a
            // genuine absence.
            *slot.load_state.write() = if !*USER_RELAYS_APPLIED.peek() {
                Nip78LoadState::Failed("User relays not applied, retry needed".into())
            } else {
                Nip78LoadState::LoadedDefaults
            };
            return Ok(None);
        }
        Err(e) => {
            mark_failed(e, slot.load_state);
            return Ok(None);
        }
    };

    // Step 4: decrypt + apply, under the apply mutex (event-id dedup and
    // phantom-decrypt prevention — see `apply::check_and_lock`).
    let event_id = event.id;
    let guard = check_and_lock(
        event_id,
        BlobSource::Relay,
        slot.event_id,
        slot.last_published,
    )
    .await;
    if !crate::stores::auth_store::session_current(generation) {
        log::info!("load {}: session changed, not applying", slot.name);
        return Ok(None);
    }
    let guard = match guard {
        Some(guard) => guard,
        None => {
            // This very event was applied earlier in the session (a live
            // update got there first): the blob is in the signals, which is
            // what `Loaded` means.
            *slot.load_state.write() = Nip78LoadState::Loaded;
            return Ok(None);
        }
    };
    let blob = match B::open(event.content).await {
        Ok(blob) => blob,
        Err(e) => {
            mark_failed(e, slot.load_state);
            return Ok(None);
        }
    };
    if !crate::stores::auth_store::session_current(generation) {
        log::info!("load {}: session changed during decrypt, not applying", slot.name);
        return Ok(None);
    }
    blob.apply(BlobSource::Relay);

    // Cache the decrypted blob.
    if let Ok(json) = serde_json::to_string(&blob) {
        let _ = crate::platform::storage::set(&cache_key, &json);
    }
    mark_applied(guard, slot.event_id, slot.load_state);
    Ok(Some(blob))
}

/// Load the unified user preferences blob (`nostr.blue/prefs`), encrypted
/// with the main signer.
pub async fn load_user_prefs() -> Result<Option<UserPrefsBlob>, String> {
    load_slot::<UserPrefsBlob>().await
}

/// Load the unified Mostro preferences blob (`nostr.blue/p2p`), encrypted
/// with the Mostro identity key (sync NIP-44 via `private_app_data`).
pub async fn load_mostro_prefs() -> Result<Option<MostroPrefsBlob>, String> {
    load_slot::<MostroPrefsBlob>().await
}
