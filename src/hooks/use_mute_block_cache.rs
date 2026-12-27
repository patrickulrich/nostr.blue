//! Centralized mute/block cache hook backed by the shared single-flight
//! [`MUTE_LIST_CACHE`](crate::stores::nostr_client::MUTE_LIST_CACHE).
//!
//! Automatically hydrates and re-projects when the user logs in/out, switches
//! accounts, invalidates the mute list, or the client initializes — without
//! spawning per-component relay fetches.
use dioxus::prelude::*;
use std::collections::HashSet;
use std::rc::Rc;

/// Cache signal type for muted posts / blocked users / muted words.
pub type MuteBlockCache = Signal<Option<Rc<HashSet<String>>>>;

/// Returns (cached_muted_posts, cached_blocked_users, cached_muted_words) signals.
/// All are `MuteBlockCache` (`Signal<Option<Rc<HashSet<String>>>>`) for O(1) lookups.
#[allow(clippy::type_complexity)]
pub fn use_mute_block_cache() -> (MuteBlockCache, MuteBlockCache, MuteBlockCache) {
    let mut cached_muted_posts: Signal<Option<Rc<HashSet<String>>>> = use_signal(|| None);
    let mut cached_blocked_users: Signal<Option<Rc<HashSet<String>>>> = use_signal(|| None);
    let mut cached_muted_words: Signal<Option<Rc<HashSet<String>>>> = use_signal(|| None);
    let mut last_projected: Signal<Option<(String, u32)>> = use_signal(|| None);

    use_effect(move || {
        let client_initialized = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
        let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        let auth_state = crate::stores::auth_store::AUTH_STATE.read().clone();
        let current_pubkey = auth_state.pubkey.clone();
        let current_token = *crate::stores::nostr_client::MUTE_BLOCK_INVALIDATE.read();
        let shared = crate::stores::nostr_client::MUTE_LIST_CACHE.read().clone();

        let Some(ref pk) = current_pubkey else {
            if cached_muted_posts.peek().is_some()
                || cached_blocked_users.peek().is_some()
                || cached_muted_words.peek().is_some()
            {
                cached_muted_posts.set(None);
                cached_blocked_users.set(None);
                cached_muted_words.set(None);
            }
            if last_projected.peek().is_some() {
                last_projected.set(None);
            }
            return;
        };

        if let Some(ref entry) = shared
            && entry.pubkey == *pk
            && entry.invalidate_token == current_token
        {
            let key = (pk.clone(), current_token);
            if last_projected.peek().as_ref() != Some(&key) {
                cached_muted_posts.set(Some(Rc::new((*entry.muted_posts).clone())));
                cached_blocked_users.set(Some(Rc::new((*entry.blocked_users).clone())));
                cached_muted_words.set(Some(Rc::new((*entry.muted_words).clone())));
                last_projected.set(Some(key));
            }
            return;
        }

        // Clear stale projection while awaiting the new account or invalidated list.
        if last_projected.peek().as_ref() != Some(&(pk.clone(), current_token))
            && (cached_muted_posts.peek().is_some()
                || cached_blocked_users.peek().is_some()
                || cached_muted_words.peek().is_some())
        {
            cached_muted_posts.set(None);
            cached_blocked_users.set(None);
            cached_muted_words.set(None);
            last_projected.set(None);
        }

        if crate::stores::nostr_client::mute_list_hydration_ready(
            &auth_state,
            client_initialized,
            has_signer,
            user_relays_applied,
        ) {
            crate::stores::nostr_client::ensure_mute_list_hydrated();
        }
    });

    (cached_muted_posts, cached_blocked_users, cached_muted_words)
}
