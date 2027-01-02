//! Load the unified preference blobs.
//!
//! One load answers a question with three different answers — the blob is
//! in the signals, the user has no such blob, or the load could not
//! complete — and the caller ([`super::migration::load_preferences`])
//! branches on exactly that, so the answer is a [`SlotLoad`] rather than an
//! `Option` with the failure cases folded in.

use std::time::Duration;

use dioxus::prelude::*;
use nostr::event::Kind;

use crate::stores::nostr_client::fetch_newest_with_quorum;
use crate::stores::relay::{wait_for_user_relays, USER_RELAYS_APPLIED};
use crate::stores::ui::sidebar_store::Nip78LoadState;
use crate::stores::user_prefs::apply::{check_and_lock, mark_applied, mark_failed, BlobSource};
use crate::stores::user_prefs::blob::UserPrefsBlob;
use crate::stores::user_prefs::PrefsBlob;

/// How long the loader waits for the user's NIP-65 relays to join the pool.
/// Returns immediately once `USER_RELAYS_APPLIED` flips; 12 s avoids premature
/// cold-start failures on mobile before outbox relays finish handshaking.
const RELAY_GATE: Duration = Duration::from_secs(12);
/// How long the fetch may run before it answers with what it has.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// What one slot's load came to.
#[derive(Debug)]
pub enum SlotLoad<B> {
    /// The blob is in the signals. `None` for the one case where it was not
    /// decrypted now: this very event was already applied earlier in the
    /// session (a live update got there first), so prompting the signer
    /// again would buy nothing.
    Applied(Option<B>),
    /// No event for this slot came back — a genuine absence, or a fetch that
    /// ran before the user's relays joined the pool (the load state tells
    /// those apart). Either way the legacy d-tags are the only source.
    NotFound,
    /// The load could not complete: signed out, no client, the session
    /// changed underneath it, or the fetch or decrypt failed. The slot's
    /// load state says which, and a `Failed` one is what the boot retry
    /// picks up.
    Unavailable,
}

/// Load one preference blob for the signed-in account.
///
/// Flow:
/// 1. Read the localStorage cache (instant UI).
/// 2. Wait for user relays (`wait_for_user_relays` gate).
/// 3. Fetch the slot's d-tag, newest version first
///    ([`fetch_newest_with_quorum`]).
/// 4. Decrypt + apply to the existing per-store GlobalSignals.
///
/// Every exit settles the slot's load state: nothing that waits on it (the
/// terms checks, the retry watchers) is left waiting on a load that already
/// ended.
///
/// A load that finishes after logout must not apply to the next session's
/// signals: the session generation is checked after each await that
/// precedes a write.
pub async fn load_slot<B: PrefsBlob>() -> SlotLoad<B> {
    let slot = B::SLOT;
    if !crate::stores::auth_store::is_authenticated() {
        *slot.load_state.write() = Nip78LoadState::LoadedDefaults;
        return SlotLoad::Unavailable;
    }
    let generation = crate::stores::auth_store::session_generation();
    let pubkey = match crate::stores::nostr_client::get_cached_pubkey() {
        Ok(pubkey) => pubkey,
        Err(_) => {
            mark_failed("account not ready", slot.load_state);
            return SlotLoad::Unavailable;
        }
    };
    let cache_key = format!("{}{pubkey}", slot.cache_prefix);

    // Step 1: localStorage cache for instant UI.
    if let Ok(cached_json) = crate::platform::storage::get::<String>(&cache_key)
        && let Ok(blob) = serde_json::from_str::<B>(&cached_json) {
            log::debug!("load {}: applying cached blob", slot.name);
            blob.apply(BlobSource::Cache);
        }

    // Step 2: relay readiness gate.
    *slot.load_state.write() = Nip78LoadState::Loading;
    wait_for_user_relays(
        RELAY_GATE,
        &format!("user_prefs::load_{}_prefs", slot.name),
    )
    .await;
    if !crate::stores::auth_store::session_current(generation) {
        log::info!(
            "load {}: session changed while waiting for user relays, aborting",
            slot.name
        );
        return SlotLoad::Unavailable;
    }
    // Acquire client AFTER `wait_for_user_relays` (R7) so a `rebuild_client()`
    // during the wait never leaves the fetch bound to a shut-down `Arc<Client>`.
    let Some(client) = crate::stores::nostr_client::get_client() else {
        mark_failed("client not ready", slot.load_state);
        return SlotLoad::Unavailable;
    };

    // Step 3: fetch via quorum-EOSE.
    let filter = nostr::filter::Filter::new()
        .author(pubkey)
        .kind(Kind::ApplicationSpecificData)
        .identifier(slot.d_tag)
        .limit(1);
    let fetched = fetch_newest_with_quorum(&client, filter, FETCH_TIMEOUT).await;
    if !crate::stores::auth_store::session_current(generation) {
        log::info!("load {}: session changed during fetch, not applying", slot.name);
        return SlotLoad::Unavailable;
    }
    let event = match fetched {
        Ok(Some(event)) => event,
        Ok(None) => {
            // Nothing came back. If the user's relays had not joined the
            // pool that is a fetch which never reached the right relays —
            // a `Failed` the boot retry picks up — and must not be read as
            // an absence; otherwise it is a genuine one.
            if !*USER_RELAYS_APPLIED.peek() {
                mark_failed(
                    "User relays not applied, retry needed",
                    slot.load_state,
                );
                return SlotLoad::Unavailable;
            }
            *slot.load_state.write() = Nip78LoadState::LoadedDefaults;
            return SlotLoad::NotFound;
        }
        Err(e) => {
            mark_failed(e, slot.load_state);
            return SlotLoad::Unavailable;
        }
    };

    // Step 4: decrypt + apply, under the apply mutex (event-id dedup,
    // phantom-decrypt prevention, and timestamp monotonicity — see
    // `apply::check_and_lock`).
    let event_id = event.id;
    let event_ts = event.created_at.as_secs();
    let guard = check_and_lock(event_id, event_ts, BlobSource::Relay, &slot).await;
    if !crate::stores::auth_store::session_current(generation) {
        log::info!("load {}: session changed, not applying", slot.name);
        return SlotLoad::Unavailable;
    }
    let Some(guard) = guard else {
        // This event was already applied or superseded by a newer one in this
        // session: the blob is in the signals, which is what `Loaded` means.
        *slot.load_state.write() = Nip78LoadState::Loaded;
        return SlotLoad::Applied(None);
    };
    let blob = match B::open(event.content).await {
        Ok(blob) => blob,
        Err(e) => {
            if !crate::stores::auth_store::session_current(generation) {
                log::info!("load {}: session changed during failed decrypt, not marking failed", slot.name);
                return SlotLoad::Unavailable;
            }
            mark_failed(e, slot.load_state);
            return SlotLoad::Unavailable;
        }
    };
    if !crate::stores::auth_store::session_current(generation) {
        log::info!("load {}: session changed during decrypt, not applying", slot.name);
        return SlotLoad::Unavailable;
    }
    blob.apply(BlobSource::Relay);

    // Cache only non-secret preference fields in plaintext platform::storage.
    let cacheable = blob.sanitized_for_local_cache();
    if let Ok(json) = serde_json::to_string(&cacheable) {
        let _ = crate::platform::storage::set(&cache_key, &json);
    }
    mark_applied(guard, &slot);
    SlotLoad::Applied(Some(blob))
}

/// Load the unified user preferences blob (`nostr.blue/prefs`), encrypted
/// with the main signer.
pub async fn load_user_prefs() -> SlotLoad<UserPrefsBlob> {
    load_slot::<UserPrefsBlob>().await
}
