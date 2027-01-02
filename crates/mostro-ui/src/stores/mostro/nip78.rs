//! Mostro P2P exchange Terms-of-Service acceptance.
//!
//! Before a user can take a Mostro order or browse Mostro-sourced orders, they
//! must accept a disclaimer. The acceptance is recorded in the main
//! preference blob (`nostr.blue/prefs`, its `p2p_terms_accepted` field), which
//! is what carries it across a user's devices, and in a local cache so an
//! offline device is not stuck on the spinner.
//!
//! It used to be a standalone NIP-78 event (`nostr.blue/p2p/terms`). That
//! event is no longer written. It is still read — as the migration fallback
//! for an acceptance that predates the blob carrying it — through the same
//! three-source resolution every terms question goes through
//! (`user_prefs::migration::resolve_terms_acceptance`).
//!
//! The post-login pipeline calls [`check_p2p_terms_accepted`] with the other
//! preference loads. A lazy fallback in `P2PHome` re-runs it for deep-link
//! direct nav.

use dioxus::prelude::*;
use nostr::prelude::*;
use nostr::event::Event as NostrEvent;
use serde::{Deserialize, Serialize};
use std::result::Result;
use std::time::Duration;

use crate::platform::storage;
use crate::stores::auth_store;
use crate::stores::nostr_client;
use crate::stores::nostr_client::fetch_newest_with_quorum;

/// d-tag of the legacy standalone Mostro terms event. Read only, as a
/// migration fallback; never written.
pub const P2P_TERMS_D_TAG: &str = "nostr.blue/p2p/terms";

/// Bump this to force all users to re-accept the terms.
pub const P2P_TERMS_VERSION: u32 = 1;

/// Cache key for offline-friendly terms check.
const CACHE_KEY_VERSION: &str = "p2p_terms_accepted_version";

/// `None` = not yet checked, `Some(true)` = accepted (current version), `Some(false)` = not accepted.
pub static P2P_TERMS_ACCEPTED: GlobalSignal<Option<bool>> = Signal::global(|| None);
/// Last accepted terms version found in the blob, on relays or in cache.
pub static P2P_TERMS_VERSION_ACCEPTED: GlobalSignal<Option<u32>> = Signal::global(|| None);

/// Payload of the legacy standalone event. Still parsed when one is read.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct P2PTermsAcceptance {
    pub accepted_at: u64,
    pub version: u32,
}

fn active_terms_cache_key() -> String {
    let pk = dioxus::core::Runtime::try_current().and_then(|_| auth_store::get_pubkey());
    nostrblue_core::lifecycle::mostro_storage_keys::p2p_terms_version_key(pk.as_deref())
}

/// Read the local cache (per-account scoped with one-time migration from legacy unscoped key).
fn read_cache() -> Option<u32> {
    let scoped = active_terms_cache_key();
    if let Ok(v) = storage::get::<u32>(&scoped) {
        return Some(v);
    }
    if scoped != CACHE_KEY_VERSION
        && let Ok(v) = storage::get::<u32>(CACHE_KEY_VERSION)
    {
        let _ = storage::set(&scoped, &v);
        let _ = storage::delete(CACHE_KEY_VERSION);
        return Some(v);
    }
    None
}

fn write_cache(version: u32) -> Result<(), String> {
    let scoped = active_terms_cache_key();
    storage::set(&scoped, &version)
        .map_err(|e| format!("failed to persist terms cache: {e}"))
}

/// Verify a legacy event: pubkey matches user, event.verify() passes,
/// content decrypts/deserializes to a valid `P2PTermsAcceptance` with
/// version >= current.
///
/// Tries NIP-44 decryption first (the encrypted format). If that fails,
/// falls back to plaintext JSON (events published before the encryption
/// upgrade), via `private_app_data::decrypt_from_self_or_legacy`.
///
/// Returns `Some(version)` on success, `None` on any failure.
fn evaluate_event(event: &NostrEvent, user_pubkey: &PublicKey) -> Option<u32> {
    if event.pubkey != *user_pubkey {
        return None;
    }
    if event.verify().is_err() {
        return None;
    }
    let parsed: P2PTermsAcceptance =
        crate::stores::private_app_data::decrypt_from_self_or_legacy(&event.content).ok()?;
    if parsed.version >= P2P_TERMS_VERSION {
        Some(parsed.version)
    } else {
        None
    }
}

/// Check whether the user has accepted the current version of the terms.
///
/// The sources, in order of authority (`resolve_terms_acceptance`): the
/// local cache; the main preference blob, whose load is waited for; and the
/// legacy standalone event, only when the blob did not settle the question.
/// The legacy event can only turn acceptance on — an account whose blob says
/// accepted stays accepted though no standalone event exists.
pub async fn check_p2p_terms_accepted() -> Result<bool, String> {
    let generation = auth_store::session_generation();
    if nostrblue_core::lifecycle::mostro_host_port().is_some_and(|p| p.has_accepted_app_terms()) {
        *P2P_TERMS_VERSION_ACCEPTED.write() = Some(P2P_TERMS_VERSION);
        *P2P_TERMS_ACCEPTED.write() = Some(true);
        return Ok(true);
    }
    let cached = read_cache().is_some_and(|version| version >= P2P_TERMS_VERSION);
    let accepted = match nostrblue_core::lifecycle::mostro_host_port() {
        Some(port) => {
            port.resolve_terms_acceptance(
                cached,
                || *P2P_TERMS_ACCEPTED.peek() == Some(true),
                Box::pin(read_legacy_acceptance()),
            )
            .await?
        }
        None => cached || *P2P_TERMS_ACCEPTED.peek() == Some(true),
    };
    if !auth_store::session_current(generation) {
        return Ok(false);
    }
    if accepted {
        let version = (*P2P_TERMS_VERSION_ACCEPTED.peek())
            .or(read_cache())
            .unwrap_or(P2P_TERMS_VERSION);
        *P2P_TERMS_VERSION_ACCEPTED.write() = Some(version);
        *P2P_TERMS_ACCEPTED.write() = Some(true);
    } else {
        // Not over an acceptance that landed meanwhile (the blob may have
        // settled while the legacy event was being read).
        let mut accepted = P2P_TERMS_ACCEPTED.write();
        if *accepted != Some(true) {
            *accepted = Some(false);
        }
    }
    Ok(accepted)
}

/// The migration fallback: the standalone `nostr.blue/p2p/terms` event, for
/// an account whose acceptance predates the blob carrying it. Records the
/// version it finds, in the cache and in the signal the blob snapshot reads,
/// so the next save of the blob carries it.
async fn read_legacy_acceptance() -> Result<bool, String> {
    let generation = auth_store::session_generation();
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::from(30078))
        .identifier(P2P_TERMS_D_TAG)
        .limit(1);
    // Gate: ensure the user's NIP-65 outbox relays are in the pool before
    // fetching, so we query the right relays (not the bootstrap set).
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "mostro::nip78::read_legacy_acceptance",
    )
    .await;
    if !auth_store::session_current(generation) {
        return Err("the session changed while the terms were being read".to_string());
    }
    nostr_client::ensure_relays_ready(&client).await;
    let fetched = fetch_newest_with_quorum(&client, filter, Duration::from_secs(6)).await;
    if !auth_store::session_current(generation) {
        return Err("the session changed while the terms were being read".to_string());
    }
    match fetched {
        Ok(maybe_event) => {
            let accepted_version = maybe_event
                .as_ref()
                .and_then(|event| evaluate_event(event, &pubkey));
            match accepted_version {
                Some(version) => {
                    let _ = write_cache(version);
                    *P2P_TERMS_VERSION_ACCEPTED.write() = Some(version);
                    Ok(true)
                }
                None => Ok(false),
            }
        }
        // The cache has already been consulted (it runs first in the
        // resolution); there is no older source to fall back to.
        Err(e) => Err(format!("Failed to check terms: {e}")),
    }
}

/// Record the user's acceptance of the current `P2P_TERMS_VERSION`.
///
/// The acceptance is local at once — the cache and the signals — and is
/// synced by the main preference blob, which is published now rather than
/// after the debounce. The blob is NIP-44 encrypted to self, so the
/// acceptance timestamp and version are not public.
///
/// A failed publish (a dismissed signer prompt, no relay) is logged and
/// leaves the snapshot queued for the next flush; it does not undo a
/// decision the user just made, and this device is not asked again.
pub async fn accept_p2p_terms() -> Result<(), String> {
    if !auth_store::is_authenticated() {
        return Err("Not authenticated".to_string());
    }

    // Create the Mostro identity on first acceptance: load an existing
    // mnemonic, or generate a fresh one. This is the only place a new
    // user's Mostro keys are created (boot `init()` is load-only). Doing it
    // here means the mnemonic is in the blob published below — its backup
    // is snapshotted with the acceptance — so it survives a localStorage
    // wipe and syncs across devices.
    super::keys::ensure_generated();

    write_cache(P2P_TERMS_VERSION)?;
    *P2P_TERMS_VERSION_ACCEPTED.write() = Some(P2P_TERMS_VERSION);
    *P2P_TERMS_ACCEPTED.write() = Some(true);
    if let Some(port) = nostrblue_core::lifecycle::mostro_host_port()
        && let Err(e) = port.publish_main_prefs_now().await
    {
        log::warn!(
            "accept_p2p_terms: the main blob was not published ({e}); \
             the acceptance stays queued for the next flush"
        );
    }
    Ok(())
}

/// Clear in-memory terms signals only (pure memory — used on Web Vault lock and
/// `account_reset::reset_account_signals`).
pub fn clear_memory() {
    if dioxus::core::Runtime::try_current().is_some() {
        *P2P_TERMS_ACCEPTED.write() = None;
        *P2P_TERMS_VERSION_ACCEPTED.write() = None;
    }
}

/// Reset the local cache and in-memory signals. Used when logging out.
/// Wipe local terms cache + in-memory signals for a specific account (used on logout).
pub fn reset_for_account(account_pubkey: Option<&str>) {
    let scoped =
        nostrblue_core::lifecycle::mostro_storage_keys::p2p_terms_version_key(account_pubkey);
    let _ = storage::delete(&scoped);
    let _ = storage::delete(CACHE_KEY_VERSION);
    clear_memory();
}

/// Wipe local terms cache + in-memory signals.
pub fn reset() {
    let pk = dioxus::core::Runtime::try_current().and_then(|_| auth_store::get_pubkey());
    reset_for_account(pk.as_deref());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_p2p_terms_d_tag_matches_convention() {
        // The d-tag follows the project's "nostr.blue/<feature>" convention
        // (see sidebar_store.rs, reactions_store.rs, etc.)
        assert!(P2P_TERMS_D_TAG.starts_with("nostr.blue/"));
        assert!(P2P_TERMS_D_TAG.ends_with("/terms"));
    }

    #[test]
    fn test_p2p_terms_version_is_positive() {
        const {
            assert!(P2P_TERMS_VERSION >= 1);
        }
    }

    #[test]
    fn test_p2p_terms_acceptance_serde_roundtrip() {
        let payload = P2PTermsAcceptance {
            accepted_at: 1_700_000_000,
            version: 1,
        };
        let json = serde_json::to_string(&payload).unwrap();
        let parsed: P2PTermsAcceptance = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.accepted_at, payload.accepted_at);
        assert_eq!(parsed.version, payload.version);
    }

    /// The legacy event is only trusted when it is the user's own, signed,
    /// and carries the current version.
    #[test]
    fn a_legacy_event_must_be_signed_by_the_user_and_current() {
        use nostr::event::{EventBuilder, FinalizeEvent, Tag};
        // Trying the encrypted format first reads the Mostro keys, which is
        // a signal read: it needs a runtime. A fresh one has no Mostro key,
        // which leaves exactly the plaintext legacy path under test.
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus::core::ScopeId::ROOT, || {
            let user = Keys::generate();
            let other = Keys::generate();
            let version = P2P_TERMS_VERSION + 1;
            let signed = |who: &Keys, content: &str| {
                EventBuilder::new(Kind::Custom(30078), content)
                    .tags([Tag::identifier(P2P_TERMS_D_TAG)])
                    .finalize(who)
                    .unwrap()
            };
            let acceptance = |version: u32| {
                serde_json::to_string(&P2PTermsAcceptance {
                    accepted_at: 1,
                    version,
                })
                .unwrap()
            };
            let me = user.public_key();

            // Plaintext legacy payload, signed by the user, current: accepted.
            assert_eq!(
                evaluate_event(&signed(&user, &acceptance(version)), &me),
                Some(version)
            );
            // The same payload signed by someone else, or an outdated
            // version: not an acceptance.
            assert_eq!(evaluate_event(&signed(&other, &acceptance(version)), &me), None);
            assert_eq!(
                evaluate_event(&signed(&user, &acceptance(0)), &me),
                None,
                "a version below the current one must be re-accepted"
            );
            assert_eq!(evaluate_event(&signed(&user, "not an acceptance"), &me), None);
        });
    }
}
