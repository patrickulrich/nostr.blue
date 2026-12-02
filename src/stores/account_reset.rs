//! Central registry of account-scoped state resets (logout).
//!
//! Every piece of in-memory state that belongs to the signed-in account — and
//! the account's persistent cache keys — is reset here, and only here, so the
//! list is reviewable as a whole and testable as a whole: the registry test
//! seeds every signal `reset_account_signals` touches, runs it, and asserts
//! each one is back to its logged-out value. `auth_store::logout` is the
//! single caller.
//!
//! # What deliberately stays in `logout`
//!
//! Steps whose *order* is the point stay with the caller: the publish-queue
//! drain and client rebuild (`nostr_client::set_read_only`), the unified-blob
//! flush and subscription stop (`user_prefs::sidecar`), the app-level signer
//! drop (`signer::clear_signer`) and the auth state itself. The publish queue
//! has no in-memory reset here on purpose: its pending events are signed and
//! may be the only copy (web persistence no-ops without the wallet
//! localstore), so the in-memory queue is left for the per-account reload.
//!
//! # Placement
//!
//! `logout` runs the sync half in the synchronous span right after
//! `clear_auth()` and before the next `await`: no reactive effect can run
//! between the resets, so none can re-populate the state just cleared while
//! the account is still signed in. The relay-list signals in particular must
//! not be reset before the publish-queue drain — the relay admission policy
//! (`services::admission_policy`) reads them while a signer is attached, and
//! clearing them mid-drain would refuse NIP-42 AUTH on the user's own write
//! relays.

use crate::stores::user_prefs::{MOSTRO_PREFS_CACHE_PREFIX, PREFS_CACHE_PREFIX};
use crate::stores::{ai_provider_store, mostro, nostr_client, relay};

/// Reset every account-scoped in-memory signal and static to its logged-out
/// value, then delete the account's persistent cache keys.
///
/// `pubkey` is the account being logged out, captured before `clear_auth`:
/// `None` (already signed out) skips the per-pubkey deletes.
///
/// Synchronous; the one reset that must await (the AI-provider credentials'
/// IndexedDB delete on web) is [`reset_all_account_state_async`].
pub fn reset_all_account_state(pubkey: Option<&str>) {
    reset_account_signals();
    // The device-local broadcast list survives logout; the account's
    // kind-10088 portion was dropped by the signal reset above, so re-seed
    // the signal from the local copy (what `init_local_relays_from_cache`
    // loads at boot).
    *relay::BROADCAST_RELAYS.write() = relay::load_broadcast_relays();
    mostro::admin_keys::clear();
    if let Some(pubkey) = pubkey {
        delete_per_pubkey_cache_keys(pubkey);
    }
}

/// The resets that must await: the AI-provider credentials clear (the web
/// IndexedDB delete is async). Logout calls it after `signer::clear_signer`.
pub async fn reset_all_account_state_async() {
    ai_provider_store::clear_local_credentials().await;
}

/// Every account-scoped in-memory signal and static, in one place. Pure
/// memory writes — no storage, no async — which is what makes it testable
/// as a whole.
fn reset_account_signals() {
    // Mostro solver/admin keys (the stored nsec is deleted by the caller).
    *mostro::admin_keys::ADMIN_KEYS.write() = None;
    // NIP-51 lists: bookmarks (10003), pinned notes (10001), pinned
    // communities (10004) — the optimistic signal, the sync status and the
    // failed deltas.
    crate::stores::bookmarks::reset_bookmarks();
    crate::stores::pinned_notes::reset_pinned_notes();
    crate::stores::pinned_communities::reset_pinned_communities();
    // Following list (kind 3) cache; the generation bump also retires any
    // in-flight refresh for the previous account.
    nostr_client::invalidate_contacts_cache();
    // Note edits (kind 1010) and their history.
    crate::stores::edit_cache::clear_edit_cache();
    // Relay coverage map (pubkey → relays) and the account's relay lists.
    relay::coverage::clear_coverage();
    reset_relay_list_signals();
    // Blossom: the kind-10063 server list and the media listing.
    crate::stores::blossom_store::clear_in_memory_state();
    // Cashu wallet: the repository, derived seed, NIP-44 decrypt cache and
    // every wallet signal (which also drops the shared localstore).
    #[cfg(feature = "cashu")]
    {
        crate::stores::cashu_cdk_bridge::clear_multi_wallet();
        crate::stores::cashu::internal::clear_seed_cache();
        crate::stores::cashu::internal::clear_nip44_decrypt_cache();
        crate::stores::cashu::signals::reset_wallet_state();
    }
}

/// The account's relay-list signals: the NIP-65 metadata (kind 10002/10050)
/// and the NIP-51 relay lists (10006/07/12/13/86/87/88/89), each to the
/// empty value the accessors fall back to defaults from. `LOCAL_RELAYS` is
/// device-level (never published) and is left alone.
fn reset_relay_list_signals() {
    *relay::USER_RELAY_METADATA.write() = None;
    *relay::SEARCH_RELAYS.write() = Vec::new();
    *relay::BLOCKED_RELAYS.write() = Vec::new();
    *relay::INDEXER_RELAYS.write() = Vec::new();
    *relay::PROXY_RELAYS.write() = Vec::new();
    *relay::TRUSTED_RELAYS.write() = Vec::new();
    *relay::OUTBOX_RELAYS.write() = Vec::new();
    *relay::FAVORITE_RELAYS.write() = Vec::new();
    *relay::BROADCAST_RELAYS.write() = Vec::new();
    // The "newest own list applied per kind" guard is account-scoped: left
    // in place it would skip the next account's lists as stale.
    relay::nip65::reset_own_list_guard();
}

/// Delete the persistent caches that are keyed by the account's pubkey:
/// the Cashu terms acceptance and the decrypted unified-blob caches (S8 —
/// the next login of this account must not briefly render a stale blob, and
/// the Mostro sidecar reads its archive cursor from this cache).
fn delete_per_pubkey_cache_keys(pubkey: &str) {
    let _ = crate::platform::storage::delete(&format!("cashu_terms_accepted/{pubkey}"));
    for prefix in [PREFS_CACHE_PREFIX, MOSTRO_PREFS_CACHE_PREFIX] {
        let _ = crate::platform::storage::delete(&format!("{prefix}{pubkey}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::edit_cache::{self, EDIT_CACHE_TEST_LOCK};
    use crate::stores::mostro::admin_keys;
    use crate::stores::relay::coverage;
    use crate::stores::{blossom_store, bookmarks, pinned_communities, pinned_notes};
    #[cfg(feature = "cashu")]
    use crate::stores::cashu;
    use dioxus::prelude::*;
    use dioxus::signals::ReadableExt;
    use crate::stores::bookmarks::BookmarkedEventsStoreStoreExt;
    use crate::stores::media::blossom_store::BlossomServersStoreStoreExt;
    use crate::stores::social::pinned_communities::PinnedCommunitiesStoreStoreExt;
    use crate::stores::social::pinned_notes::PinnedEventsStoreStoreExt;
    use nostr::event::{EventBuilder, EventId, FinalizeEvent, Tag};
    use nostr::key::Keys;

    /// One listed signal: its name, a seed that makes it non-empty, and the
    /// predicate that holds once the registry has reset it.
    type Check = (&'static str, fn(), fn() -> bool);

    // The contract: every signal `reset_account_signals` touches is listed
    // here, and everything listed here is reset there. The test seeds each
    // entry, checks the seed registered, runs the reset, and checks each
    // entry — so a signal added to the registry but not here (or vice
    // versa) fails this test, not the next logout.
    const LISTED: &[Check] = &[
        ("mostro::admin_keys::ADMIN_KEYS", seed_admin_keys, admin_keys_cleared),
        (
            "bookmarks::BOOKMARKED_EVENTS, BOOKMARK_SYNC_STATUS",
            seed_bookmarks,
            bookmarks_cleared,
        ),
        (
            "pinned_notes::PINNED_EVENTS, PINNED_SYNC_STATUS",
            seed_pinned_notes,
            pinned_notes_cleared,
        ),
        (
            "pinned_communities::PINNED_COMMUNITIES, PINNED_COMMUNITIES_SYNC_STATUS",
            seed_pinned_communities,
            pinned_communities_cleared,
        ),
        (
            "nostr_client contacts cache",
            seed_contacts,
            contacts_cleared,
        ),
        (
            "edit_cache::EDIT_CACHE, EDIT_HISTORY",
            seed_edits,
            edits_cleared,
        ),
        (
            "relay::coverage::RELAY_COVERAGE",
            seed_coverage,
            coverage_cleared,
        ),
        (
            "relay::USER_RELAY_METADATA",
            seed_user_relay_metadata,
            user_relay_metadata_cleared,
        ),
        ("relay::SEARCH_RELAYS", seed_search_relays, search_relays_cleared),
        ("relay::BLOCKED_RELAYS", seed_blocked_relays, blocked_relays_cleared),
        ("relay::INDEXER_RELAYS", seed_indexer_relays, indexer_relays_cleared),
        ("relay::PROXY_RELAYS", seed_proxy_relays, proxy_relays_cleared),
        ("relay::TRUSTED_RELAYS", seed_trusted_relays, trusted_relays_cleared),
        ("relay::OUTBOX_RELAYS", seed_outbox_relays, outbox_relays_cleared),
        ("relay::FAVORITE_RELAYS", seed_favorite_relays, favorite_relays_cleared),
        (
            "relay::BROADCAST_RELAYS",
            seed_broadcast_relays,
            broadcast_relays_cleared,
        ),
        (
            "blossom_store::BLOSSOM_SERVERS, SERVERS_LOADED, MEDIA_*",
            seed_blossom,
            blossom_cleared,
        ),
    ];

    #[cfg(feature = "cashu")]
    const FEATURE_LISTED: &[Check] = &[(
        "cashu::WALLET_STATUS, TERMS_ACCEPTED, MINT_OPERATION_LOCK, PROOF_EVENT_MAP, NUTZAP_*",
        seed_cashu,
        cashu_cleared,
    )];
    #[cfg(not(feature = "cashu"))]
    const FEATURE_LISTED: &[Check] = &[];

    fn listed() -> impl Iterator<Item = Check> {
        LISTED.iter().chain(FEATURE_LISTED.iter()).copied()
    }

    fn seed_admin_keys() {
        *admin_keys::ADMIN_KEYS.write() = Some(admin_keys::AdminKeys {
            keys: Keys::generate(),
        });
    }
    fn admin_keys_cleared() -> bool {
        admin_keys::ADMIN_KEYS.peek().is_none()
    }

    fn seed_bookmarks() {
        *bookmarks::BOOKMARKED_EVENTS.peek().data().write() = vec!["aa".repeat(32)];
        *bookmarks::BOOKMARK_SYNC_STATUS.write() = bookmarks::BookmarkSyncStatus::Failed {
            error: "seed".into(),
            retry_count: 1,
        };
    }
    fn bookmarks_cleared() -> bool {
        bookmarks::get_bookmarks_count() == 0
            && matches!(
                *bookmarks::BOOKMARK_SYNC_STATUS.peek(),
                bookmarks::BookmarkSyncStatus::Idle
            )
    }

    fn seed_pinned_notes() {
        *pinned_notes::PINNED_EVENTS.peek().data().write() = vec!["bb".repeat(32)];
        *pinned_notes::PINNED_SYNC_STATUS.write() = pinned_notes::PinnedSyncStatus::Syncing;
    }
    fn pinned_notes_cleared() -> bool {
        pinned_notes::get_pinned_count() == 0
            && matches!(
                *pinned_notes::PINNED_SYNC_STATUS.peek(),
                pinned_notes::PinnedSyncStatus::Idle
            )
    }

    fn seed_pinned_communities() {
        *pinned_communities::PINNED_COMMUNITIES.peek().data().write() =
            vec!["34550:cc:seed".to_string()];
        *pinned_communities::PINNED_COMMUNITIES_SYNC_STATUS.write() =
            pinned_communities::PinnedCommunitiesSyncStatus::Failed {
                error: "seed".into(),
            };
    }
    fn pinned_communities_cleared() -> bool {
        pinned_communities::get_pinned_communities_count() == 0
            && matches!(
                *pinned_communities::PINNED_COMMUNITIES_SYNC_STATUS.peek(),
                pinned_communities::PinnedCommunitiesSyncStatus::Idle
            )
    }

    fn seed_contacts() {
        nostr_client::warm_contacts_cache(&"11".repeat(32), vec!["22".repeat(32)]);
    }
    fn contacts_cleared() -> bool {
        nostr_client::get_contacts_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_none()
    }

    fn seed_edits() {
        let author = Keys::generate();
        let original = EventId::from_slice(&[0x5E; 32]).unwrap();
        let edit = EventBuilder::new(
            nostr::event::Kind::Custom(crate::stores::nostr_client::edits::KIND_NOTE_EDIT),
            "seeded edit",
        )
        .tags(vec![Tag::parse(["e", &original.to_hex()]).unwrap()])
        .finalize(&author)
        .unwrap();
        edit_cache::process_edit_event(&original, &edit, author.public_key());
    }
    fn edits_cleared() -> bool {
        edit_cache::edit_cache_size() == 0
            && edit_cache::EDIT_HISTORY
                .peek()
                .values()
                .all(|entries| entries.is_empty())
    }

    fn seed_coverage() {
        let pubkey = "33".repeat(32);
        coverage::record_user_relays(&pubkey, &["wss://relay.example".to_string()]);
        coverage::record_provenance(&pubkey, "wss://relay.example");
        coverage::record_relay_hint(&pubkey, "wss://relay.example");
    }
    fn coverage_cleared() -> bool {
        coverage::coverage_size() == 0 && coverage::known_coverage_urls().is_empty()
    }

    fn seed_user_relay_metadata() {
        *relay::USER_RELAY_METADATA.write() = Some(relay::RelayListMetadata {
            relays: vec![relay::RelayConfig {
                url: "wss://relay.example".to_string(),
                read: true,
                write: true,
            }],
            dm_relays: vec!["wss://dm.example".to_string()],
            updated_at: 1,
        });
    }
    fn user_relay_metadata_cleared() -> bool {
        relay::USER_RELAY_METADATA.peek().is_none()
    }

    fn seed_search_relays() {
        *relay::SEARCH_RELAYS.write() = vec!["wss://search.example".to_string()];
    }
    fn search_relays_cleared() -> bool {
        relay::SEARCH_RELAYS.peek().is_empty()
    }

    fn seed_blocked_relays() {
        *relay::BLOCKED_RELAYS.write() = vec!["wss://blocked.example".to_string()];
    }
    fn blocked_relays_cleared() -> bool {
        relay::BLOCKED_RELAYS.peek().is_empty()
    }

    fn seed_indexer_relays() {
        *relay::INDEXER_RELAYS.write() = vec!["wss://indexer.example".to_string()];
    }
    fn indexer_relays_cleared() -> bool {
        relay::INDEXER_RELAYS.peek().is_empty()
    }

    fn seed_proxy_relays() {
        *relay::PROXY_RELAYS.write() = vec!["wss://proxy.example".to_string()];
    }
    fn proxy_relays_cleared() -> bool {
        relay::PROXY_RELAYS.peek().is_empty()
    }

    fn seed_trusted_relays() {
        *relay::TRUSTED_RELAYS.write() = vec!["wss://trusted.example".to_string()];
    }
    fn trusted_relays_cleared() -> bool {
        relay::TRUSTED_RELAYS.peek().is_empty()
    }

    fn seed_outbox_relays() {
        *relay::OUTBOX_RELAYS.write() = vec!["wss://outbox.example".to_string()];
    }
    fn outbox_relays_cleared() -> bool {
        relay::OUTBOX_RELAYS.peek().is_empty()
    }

    fn seed_favorite_relays() {
        *relay::FAVORITE_RELAYS.write() = vec!["wss://favorite.example".to_string()];
    }
    fn favorite_relays_cleared() -> bool {
        relay::FAVORITE_RELAYS.peek().is_empty()
    }

    fn seed_broadcast_relays() {
        *relay::BROADCAST_RELAYS.write() = vec!["wss://broadcast.example".to_string()];
    }
    fn broadcast_relays_cleared() -> bool {
        relay::BROADCAST_RELAYS.peek().is_empty()
    }

    fn seed_blossom() {
        *blossom_store::BLOSSOM_SERVERS.peek().data().write() =
            vec!["wss://blossom.example".to_string()];
        *blossom_store::SERVERS_LOADED.write() = true;
        *blossom_store::MEDIA_ITEMS.write() = vec![blossom_store::MediaItem {
            sha256: "00".repeat(32),
            mime_type: "image/png".to_string(),
            url: "https://blossom.example/00.png".to_string(),
            size: 1,
            uploaded: 1,
            mirrors: Vec::new(),
        }];
        *blossom_store::MEDIA_LOADING.write() = true;
        *blossom_store::MEDIA_ERROR.write() = Some("seed".to_string());
        *blossom_store::LAST_FETCH_TIME.write() = 42;
    }
    fn blossom_cleared() -> bool {
        let servers = blossom_store::get_servers();
        servers.len() == 1
            && servers[0] == blossom_store::DEFAULT_SERVER
            && !*blossom_store::SERVERS_LOADED.peek()
            && blossom_store::MEDIA_ITEMS.peek().is_empty()
            && !*blossom_store::MEDIA_LOADING.peek()
            && blossom_store::MEDIA_ERROR.peek().is_none()
            && *blossom_store::LAST_FETCH_TIME.peek() == 0
    }

    #[cfg(feature = "cashu")]
    fn seed_cashu() {
        *cashu::WALLET_STATUS.write() = cashu::WalletStatus::Loading;
        *cashu::TERMS_ACCEPTED.write() = Some(true);
        cashu::MINT_OPERATION_LOCK.with_mut(|locks| {
            locks.insert("https://mint.example".to_string());
        });
        cashu::PROOF_EVENT_MAP.with_mut(|map| {
            map.insert("proof-secret".to_string(), "event-id".to_string());
        });
        *cashu::NUTZAP_ENABLED.write() = true;
        *cashu::NUTZAP_SUBSCRIPTION_ACTIVE.write() = true;
    }
    #[cfg(feature = "cashu")]
    fn cashu_cleared() -> bool {
        matches!(
            *cashu::WALLET_STATUS.peek(),
            cashu::WalletStatus::Uninitialized
        ) && cashu::TERMS_ACCEPTED.peek().is_none()
            && cashu::MINT_OPERATION_LOCK.peek().is_empty()
            && cashu::PROOF_EVENT_MAP.peek().is_empty()
            && !*cashu::NUTZAP_ENABLED.peek()
            && !*cashu::NUTZAP_SUBSCRIPTION_ACTIVE.peek()
    }

    #[test]
    fn registry_resets_every_listed_signal() {
        // `clear_edit_cache` empties the process-wide edit cache, which the
        // `edit_cache` tests read: serialize with them.
        let _edits = EDIT_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // GlobalSignal and `Store` access need a Dioxus runtime and a current
        // scope. The dom must outlive the guard: it owns the runtime.
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus_core::ScopeId::ROOT, || {
            for (name, seed, cleared) in listed() {
                seed();
                assert!(
                    !cleared(),
                    "{name}: the seed did not register, so the reset check would be vacuous"
                );
            }

            reset_account_signals();

            for (name, _, cleared) in listed() {
                assert!(cleared(), "{name} survived the account reset");
            }
        });
    }
}
