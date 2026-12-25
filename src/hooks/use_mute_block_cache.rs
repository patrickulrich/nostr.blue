//! Centralized mute/block cache hook with automatic pubkey-tracking invalidation
//!
//! Automatically refetches when user logs in/out, switches accounts, or client initializes.
//! Uses Dioxus reactive subscription pattern: reading AUTH_STATE.read() subscribes to changes.
use crate::utils::format::safe_slice;
use dioxus::prelude::*;
use std::collections::HashSet;
use std::rc::Rc;
use crate::platform::timestamp::now_secs;
/// Cooldown period after fetch error before retrying (prevents immediate retry loops)
const FETCH_ERROR_COOLDOWN_SECS: u64 = 30;
/// Cache signal type for muted posts / blocked users
pub type MuteBlockCache = Signal<Option<Rc<HashSet<String>>>>;
/// Returns (cached_muted_posts, cached_blocked_users, cached_muted_words) signals
/// All are `MuteBlockCache` (Signal<Option<Rc<HashSet<String>>>>) for O(1) lookups
#[allow(clippy::type_complexity)]
pub fn use_mute_block_cache() -> (MuteBlockCache, MuteBlockCache, MuteBlockCache) {
    let mut cached_muted_posts: Signal<Option<Rc<HashSet<String>>>> = use_signal(|| None);
    let mut cached_blocked_users: Signal<Option<Rc<HashSet<String>>>> = use_signal(|| None);
    let mut cached_muted_words: Signal<Option<Rc<HashSet<String>>>> = use_signal(|| None);
    let mut last_fetch_error_at: Signal<Option<u64>> = use_signal(|| None);
    let mut last_pubkey: Signal<Option<String>> = use_signal(|| None);
    let mut last_invalidate_token = use_signal(|| 0u32);
    use_effect(move || {
        let client_initialized = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
        let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        let auth_state = crate::stores::auth_store::AUTH_STATE.read().clone();
        let current_pubkey = auth_state.pubkey.clone();
        let current_token = *crate::stores::nostr_client::MUTE_BLOCK_INVALIDATE.read();
        if current_token != *last_invalidate_token.peek() {
            log::debug!("Mute/block invalidation detected, clearing caches");
            cached_muted_posts.set(None);
            cached_blocked_users.set(None);
            cached_muted_words.set(None);
            last_fetch_error_at.set(None);
            last_invalidate_token.set(current_token);
        }
        if current_pubkey.is_none() {
            cached_muted_posts.set(None);
            cached_blocked_users.set(None);
            cached_muted_words.set(None);
            last_fetch_error_at.set(None);
            last_pubkey.set(None);
            return;
        }
        if let (Some(ref last), Some(ref current)) =
            (last_pubkey.peek().as_ref(), current_pubkey.as_ref())
            && last != current {
                log::debug!("Account switch detected, clearing mute/block cache");
                cached_muted_posts.set(None);
                cached_blocked_users.set(None);
                cached_muted_words.set(None);
                last_fetch_error_at.set(None);
            }
        last_pubkey.set(current_pubkey.clone());
        if !crate::stores::nostr_client::mute_list_hydration_ready(
            &auth_state,
            client_initialized,
            has_signer,
            user_relays_applied,
        ) {
            return;
        }
        if cached_muted_posts.peek().is_some()
            && cached_blocked_users.peek().is_some()
            && cached_muted_words.peek().is_some()
        {
            return;
        }
        if let Some(error_at) = *last_fetch_error_at.peek()
            && now_secs().saturating_sub(error_at) < FETCH_ERROR_COOLDOWN_SECS {
                return;
            }
        let auth_pubkey_snapshot = current_pubkey.clone();
        let invalidate_token_snapshot = current_token;
        spawn(async move {
            match crate::stores::nostr_client::get_mute_list_data().await {
                Ok(data) => {
                    let current = crate::stores::auth_store::AUTH_STATE.peek().pubkey.clone();
                    let current_invalidate =
                        *crate::stores::nostr_client::MUTE_BLOCK_INVALIDATE.peek();
                    if current == auth_pubkey_snapshot
                        && current_invalidate == invalidate_token_snapshot
                        && auth_pubkey_snapshot.is_some()
                    {
                        if let Some(ref pk) = auth_pubkey_snapshot {
                            *crate::stores::nostr_client::MUTE_LIST_CACHE.write() =
                                Some(crate::stores::nostr_client::SharedMuteList {
                                    pubkey: pk.clone(),
                                    invalidate_token: invalidate_token_snapshot,
                                    muted_posts: std::sync::Arc::new(data.muted_posts.clone()),
                                    blocked_users: std::sync::Arc::new(data.blocked_users.clone()),
                                    muted_words: std::sync::Arc::new(data.muted_words.clone()),
                                });
                        }
                        cached_muted_posts.set(Some(Rc::new(data.muted_posts)));
                        cached_blocked_users.set(Some(Rc::new(data.blocked_users)));
                        cached_muted_words.set(Some(Rc::new(data.muted_words)));
                        last_fetch_error_at.set(None);
                    }
                }
                Err(e) => {
                    let snapshot_short =
                        auth_pubkey_snapshot.as_ref().map(|s| safe_slice(s, 8));
                    log::error!(
                        "Failed to fetch mute list: {} (snapshot={:?})",
                        e,
                        snapshot_short
                    );
                    let current = crate::stores::auth_store::AUTH_STATE.peek().pubkey.clone();
                    let current_invalidate =
                        *crate::stores::nostr_client::MUTE_BLOCK_INVALIDATE.peek();
                    if current == auth_pubkey_snapshot
                        && current_invalidate == invalidate_token_snapshot
                    {
                        last_fetch_error_at.set(Some(now_secs()));
                    }
                }
            }
        });
    });
    (cached_muted_posts, cached_blocked_users, cached_muted_words)
}
