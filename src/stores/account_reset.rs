//! Central registry of account-scoped state resets (logout).
//!
//! Every piece of in-memory state that belongs to the signed-in account — and
//! the account's persistent cache keys — is reset here, and only here, so the
//! list is reviewable as a whole and testable as a whole: the registry test
//! seeds every signal `reset_account_signals` touches, runs it, and asserts
//! each one is back to its logged-out value. `auth_store::logout` is the
//! single caller.
//!
//! # Two halves: pure memory, and storage
//!
//! [`reset_account_signals`] is the half the registry test runs, so it stays
//! free of storage and network I/O: in a host test binary the web storage
//! backend cannot run, and the native one writes the app's real data
//! directory. Resets that also delete from storage are called from
//! [`reset_all_account_state`] instead, right after it and in the same
//! synchronous span — the Mostro stores (identity keys, terms cache, node
//! config, trades, notifications, restore state), the global NIP-78
//! localStorage caches and the per-pubkey cache keys — and the one reset that
//! must await is [`reset_all_account_state_async`]. The test does not run
//! those two, so a signal that lives only behind a storage delete is not
//! covered by it.
//!
//! # What deliberately stays in `logout`
//!
//! Steps whose *order* is the point stay with the caller: the publish-queue
//! drain and client rebuild (`nostr_client::set_read_only`), the unified-blob
//! flush and subscription stop (`user_prefs::sidecar`), the credential
//! storage deletes, the NWC disconnect, the monitor unregistration, the
//! app-level signer drop (`signer::clear_signer`) and the auth state itself.
//! The publish queue has no in-memory reset here on purpose: its pending
//! events are signed and may be the only copy (web persistence no-ops without
//! the wallet localstore), so the in-memory queue is left for the per-account
//! reload.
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

use crate::stores::ui::sidebar_store::Nip78LoadState;
use crate::stores::user_prefs::{MOSTRO_PREFS_CACHE_PREFIX, PREFS_CACHE_PREFIX};
use crate::stores::{nostr_client, relay};

/// The localStorage keys of the legacy global NIP-78 & device-global stores.
/// They are global (not per-account), so the next login must not read the
/// previous user's values from them before its own have loaded (`D9`).
const LEGACY_NIP78_CACHE_KEYS: [&str; 27] = [
    "nostr_blue_settings",
    "nostr_blue_sidebar_prefs",
    "nostr_blue_reaction_prefs",
    "nostr_blue_p2p_settings",
    "nostr_blue_blossom_servers",
    "nostr_blue_watched_repos",
    "nostr_blue_forked_repos",
    "nostr_blue_weather_locations",
    "nostr_blue_weather_selected",
    "nostr_blue_weather_settings",
    "notifications_checked_at",
    "nostrblue_stories_seen",
    "nostr_blue_bible_favorite_translations",
    "nostr_blue_bible_last_position",
    "nostr_blue_bible_recent_positions_v1",
    "nostr_blue_quran_favorite_editions",
    "nostr_blue_quran_last_position",
    "nostr_nutzap_auto_redeem",
    "nostr_blue_search_history",
    "nostr_blue_mention_mru",
    "nostr_blue_recent_emojis",
    "nostr_blue_places_location",
    "nostr_blue_places_city",
    "nostr_blue_places_location:guest",
    "nostr_blue_places_city:guest",
    "nostr_blue_pow_difficulty",
    "nostr.blue/article_progress/anon",
];

/// Reset every account-scoped in-memory signal and static to its logged-out
/// value, then delete the account's persistent caches.
///
/// `pubkey` is the account being logged out, captured before `clear_auth`:
/// `None` (already signed out) skips the per-pubkey deletes.
///
/// Synchronous; the resets that must await are in
/// [`reset_all_account_state_async`].
pub fn reset_all_account_state(pubkey: Option<&str>) {
    // Run Mostro storage sweep BEFORE `reset_account_signals()` clears `TRADES`
    // and `MOSTRO_NODE_CONFIG`, so chat/backfill cleanup sees active trade and
    // daemon IDs (`H15`).
    #[cfg(feature = "mostro")]
    if let Some(port) = nostrblue_core::lifecycle::mostro_runtime_port() {
        port.reset_state_for_account(pubkey);
    } else {
        crate::routes::mostro_split::reset_mostro_storage_lightweight(pubkey);
    }
    reset_account_signals();
    nostrblue_core::stores::call_store::reset_call_state();
    crate::stores::privacy_lock::lock_all_scopes();
    // The device-local broadcast list and SOCKS5/Tor proxy survive logout;
    // re-seed both signals from their device-local copies.
    *relay::BROADCAST_RELAYS.write() = relay::load_broadcast_relays();
    use crate::stores::settings_store::AppSettingsStoreExt;
    use dioxus::signals::WritableExt;
    crate::stores::settings_store::SETTINGS
        .resolve()
        .proxy_url()
        .set(crate::stores::settings_store::load_device_proxy_url());
    for key in LEGACY_NIP78_CACHE_KEYS {
        let _ = crate::platform::storage::delete(key);
    }
    let _ = crate::platform::storage::delete("nostr_blue_quran_recent_positions_v1");
    let _ = crate::platform::storage::delete_by_prefix("nostr_blue_weather_data_");
    if let Some(pubkey) = pubkey {
        delete_per_pubkey_cache_keys(pubkey);
    }
    #[cfg(feature = "mobile_platform")]
    {
        // Always stop/clear native Android audio playback and wipe account-scoped
        // Android Auto BrowseCache on logout/account switch even when the lazy
        // `audio` split chunk never mounted.
        let _ = crate::platform::android_media::stop();
        let _ = crate::platform::android_media::clear_queue();
        let _ = crate::platform::android_media::save_browse_cache("__clear_all__", "");
    }
}

/// Reset every account-scoped in-memory signal and secret cache WITHOUT
/// deleting persisted storage/IndexedDB credentials (used when locking the
/// passphrase-protected Web vault mid-session so the session can be restored
/// seamlessly upon re-unlock).
pub fn reset_in_memory_account_state() {
    reset_account_signals();
    nostrblue_core::stores::call_store::reset_call_state();
    crate::stores::privacy_lock::lock_all_scopes();
    *relay::BROADCAST_RELAYS.write() = relay::load_broadcast_relays();
    use crate::stores::settings_store::AppSettingsStoreExt;
    use dioxus::signals::WritableExt;
    crate::stores::settings_store::SETTINGS
        .resolve()
        .proxy_url()
        .set(crate::stores::settings_store::load_device_proxy_url());
    #[cfg(feature = "mostro")]
    if let Some(port) = nostrblue_core::lifecycle::mostro_runtime_port() {
        port.clear_memory();
    }
}

/// The resets that must await: the AI-provider credentials & chat history clear
/// (the web IndexedDB delete is async) and the search-relay cache, a tokio lock.
/// Logout calls it after `signer::clear_signer`.
pub async fn reset_all_account_state_async(outgoing_pubkey: Option<&str>) {
    #[cfg(feature = "web")]
    crate::services::nsite::web_bridge::clear_web_nsite_cache().await;
    #[cfg(feature = "web")]
    if !crate::stores::auth_store::should_preserve_staged_share_on_reset() {
        crate::platform::web_share_target::clear_all_web_share_caches().await;
    }
    #[cfg(feature = "places")]
    if crate::platform::secure_storage::delete_secret_async("btcmap_session_v4")
        .await
        .is_err()
    {
        log::warn!("Could not clear the local BTCMap session");
    }
    #[cfg(feature = "ai_chat")]
    {
        // Clear AI provider credentials AND persisted AI chat history directly
        // without statically linking `nostrblue-ai-chat` into `main.wasm`
        // (handles logout even when the `ai_chat` split chunk never mounted).
        const AI_STORAGE_KEY: &str = "nostr_blue_ai_provider_state";
        const AI_ANON_STORAGE_KEY: &str = "nostr_blue_ai_provider_state_anonymous";
        let mut ai_keys_to_clear = vec![
            AI_STORAGE_KEY.to_string(),
            AI_ANON_STORAGE_KEY.to_string(),
        ];
        if let Some(pk) = outgoing_pubkey {
            let pk_lower = pk.trim().to_ascii_lowercase();
            if !pk_lower.is_empty() {
                ai_keys_to_clear.push(format!("nostr_blue_ai_provider_state_{pk_lower}"));
            }
        }
        for key in &ai_keys_to_clear {
            if let Err(e) = crate::platform::secure_storage::delete_secret_async(key).await {
                log::warn!("clear_local_credentials: failed to delete secure cache ({key}): {e}");
            }
            if let Err(e) = crate::platform::storage::delete(key) {
                log::warn!("clear_local_credentials: failed to delete local cache ({key}): {e}");
            }
        }
        #[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
        {
            let _ = outgoing_pubkey;
            if let Ok(db) = crate::platform::indexeddb::IdbKvDb::open(
                "nostr_blue_ai_providers",
                2,
                &["settings", "chat_history"],
                &[],
            )
            .await
                && let Err(e) = db.delete_all(&["settings", "chat_history"]).await
            {
                log::warn!("clear_local_credentials: failed to clear AI IndexedDB stores: {e}");
            }
        }
        #[cfg(not(all(target_arch = "wasm32", feature = "web", not(feature = "native"))))]
        {
            let _ = crate::platform::storage::delete_by_prefix("nostr_blue_ai_chat_history_");
            if let Some(pk) = outgoing_pubkey {
                let pk_lower = pk.trim().to_ascii_lowercase();
                let _ = crate::platform::storage::delete(&format!(
                    "nostr_blue_ai_chat_history_{pk}"
                ));
                let _ = crate::platform::storage::delete(&format!(
                    "nostr_blue_ai_chat_history_{pk_lower}"
                ));
                if let Ok(norm) = crate::utils::nips::nip19::normalize_pubkey(pk) {
                    let _ = crate::platform::storage::delete(&format!(
                        "nostr_blue_ai_chat_history_{norm}"
                    ));
                }
            }
            let _ = crate::platform::storage::delete("nostr_blue_ai_chat_history_anonymous");
        }
    }
    #[cfg(not(feature = "ai_chat"))]
    let _ = outgoing_pubkey;
    crate::services::search::search_relays::invalidate_search_relay_cache().await;
}

/// Every account-scoped in-memory signal and static, in one place. Pure
/// memory writes — no storage, no async — which is what makes it testable
/// as a whole.
fn reset_account_signals() {
    // Replaceable-list bookkeeping: the rebased-mutation queue, the remembered
    // published events and the mutation locks. Left in place, one account's
    // undelivered change was reconciled — and resolved its base — under the
    // next account that logged in.
    crate::stores::replaceable_publish::clear_account_state();
    nostrblue_core::stores::list_backup_guard::clear_account_state();
    // Session-scoped relay hints, interaction cache, event entity cache, and dynamically approved AUTH relays.
    relay::hint_index::clear_for_session();
    relay::nip11_info::clear_nip77_cache();
    crate::stores::subscription_coordinator::clear_coordinator_state();
    crate::stores::sub_assembler::clear_assembler_state();
    crate::hooks::use_global_interaction::clear_global_interactions();
    crate::hooks::use_viewport_engagement::clear_engaged();
    crate::services::aggregation::clear_interaction_counts_cache();
    crate::stores::event_cache::clear_event_cache();
    #[cfg(feature = "native")]
    crate::stores::ndb::clear_bridge_cache();
    crate::stores::social::content_policy::clear_session_spam_window();
    crate::services::admission_policy::clear_dynamic_auth_relays();
    crate::services::admission_policy::clear_relay_purposes();
    relay::auth_coordinator::reset_for_logout();
    crate::stores::social::wot_store::clear_wot_state();
    crate::stores::social::attestation_store::clear_attestation_state();
    crate::stores::social::agent_attestation_store::clear_agent_attestation_state();
    crate::stores::social::ratings_store::clear_ratings_cache();
    crate::stores::social::lists_store::clear_lists_state();
    crate::stores::social::user_status_store::reset_user_statuses();
    crate::stores::pow_queue::reset();
    crate::stores::publish_queue::signing::reset_default_pow_difficulty();
    crate::stores::privacy_lock::reset_in_memory_session_locks();
    *crate::services::push_notifications::PUSH_RUNTIME_STATUS.write() = Default::default();
    crate::services::brainstorm::clear_caches();
    crate::services::search::brainstorm_observer::clear_observer_cache();
    // NIP-51 lists: bookmarks (10003), pinned notes (10001) — pinned
    // communities (10004) reset via `social_spaces` vertical hook.
    crate::stores::bookmarks::reset_bookmarks();
    crate::stores::pinned_notes::reset_pinned_notes();
    // Following list (kind 3) cache; the generation bump also retires any
    // in-flight refresh for the previous account.
    nostr_client::invalidate_contacts_cache();
    // Note edits (kind 1010) and their history.
    crate::stores::edit_cache::clear_edit_cache();
    // Relay coverage map (pubkey → relays) and the account's relay lists.
    relay::coverage::clear_coverage();
    reset_relay_list_signals();
    // Refresh admission_policy mirrors synchronously so AUTH_APPROVED_RELAYS
    // and BLOCKED_RELAYS_MIRROR never stay stale across vault lock or teardown (`P2-08`).
    crate::services::admission_policy::refresh_relay_mirrors();
    // Blossom: the kind-10063 server list, media listing, URI resolution caches, and BUD-07 payment prompts/proofs.
    crate::stores::blossom_store::clear_in_memory_state();
    crate::stores::media::blossom_uri::clear_caches();
    crate::stores::media::blossom_payment::reset();
    crate::stores::nwc_store::reset_nwc_memory();
    crate::stores::wallet_balance_cache::reset_wallet_balance_cache_memory();
    #[cfg(any(
        feature = "cashu",
        feature = "scruple",
        feature = "bch",
        feature = "btc",
        feature = "spark"
    ))]
    crate::stores::clink_store::reset_clink_memory();
    // NIP-5A / NIP-5D sites & napplets: manifest cache, pinned apps, permissions, and consent broker.
    crate::stores::nsite::clear_in_memory_state();
    crate::services::nsite::broker::reset_broker_state();
    crate::utils::url_metadata::clear_url_metadata_cache();
    crate::utils::nips::dip03::clear_private_zap_cache();
    reset_nip78_preference_signals();
    reset_user_prefs_markers();
    reset_per_account_content();
    reset_caches();
    // The mute/block cache generation is bumped (not zeroed): every mounted
    // cache refetches for the logged-out state instead of showing the
    // previous account's muted and blocked lists.
    nostr_client::invalidate_mute_block_cache();
    reset_platform_and_prompt_state();
}

/// The legacy NIP-78 preference stores that run alongside the unified blobs:
/// their values and load state. Left in place, the next login briefly rendered
/// the previous user's settings, sidebar, reactions and notification pointer.
fn reset_nip78_preference_signals() {
    crate::stores::settings_store::apply_settings_granular(
        &crate::stores::settings_store::AppSettings::default(),
    );
    *crate::stores::settings_store::SETTINGS_STATE.write() = Nip78LoadState::default();
    *crate::stores::settings_store::PUBLISH_CLIENT_TAG_SAVE_PENDING.write() = None;
    *crate::stores::settings_store::SETTINGS_ERROR.write() = None;
    *crate::stores::settings_store::SETTINGS_LOADING.write() = false;
    *crate::stores::sidebar_store::SIDEBAR_ITEMS.write() = crate::stores::sidebar_store::default_sidebar_items();
    *crate::stores::sidebar_store::SIDEBAR_SLOT_COUNT.write() = crate::stores::sidebar_store::DEFAULT_MAIN_SIDEBAR_SLOTS;
    *crate::stores::sidebar_store::FAST_PASS_PREFS.write() = crate::stores::sidebar_store::FastPassPreferencesData::default();
    *crate::stores::sidebar_store::SIDEBAR_STATE.write() = Nip78LoadState::default();
    *crate::stores::create_menu_store::CREATE_MENU_PREFS.write() =
        crate::stores::create_menu_store::CreateMenuPreferencesData::default();
    *crate::stores::reactions_store::PREFERRED_REACTIONS.write() =
        crate::stores::reactions_store::default_reactions();
    *crate::stores::reactions_store::REACTIONS_STATE.write() = Nip78LoadState::default();
    *crate::stores::notifications::UNREAD_COUNT.write() = 0;
    *crate::stores::notifications::NOTIFICATIONS_CHECKED_AT.write() = 0;
    *crate::stores::notifications::PREVIOUS_CHECKED_AT.write() = 0;
    *crate::stores::notifications::LAST_PUBLISHED_AT.write() = 0;
    crate::stores::notifications::clear_notified_event_ids();
    crate::stores::notification_event_cache::clear_notification_event_cache();
    *crate::stores::ui::sync_store::SYNC_SERVICE_STATE.write() =
        crate::stores::ui::sync_store::SyncServiceState::default();
    // Unconditionally clear lightweight self-custodial wallet stores and engine
    // caches even when the lazy `/wallet` UI chunk has never mounted.
    reset_wallet_stores();
    // Run in-memory resets registered lazily by loaded vertical chunks (weather, faith, ...).
    nostrblue_core::lifecycle::run_vertical_signal_reset_hooks();
}

/// Unconditionally reset all compiled self-custodial wallet stores, seed
/// caches, and background engines on logout and Web Vault lock regardless of
/// whether the lazy `/wallet` UI chunk was ever mounted.
fn reset_wallet_stores() {
    #[cfg(feature = "cashu")]
    {
        nostrblue_wallets_ui::stores::cashu_cdk_bridge::clear_multi_wallet();
        nostrblue_wallets_ui::stores::cashu::internal::clear_seed_cache();
        nostrblue_wallets_ui::stores::cashu::internal::clear_nip44_decrypt_cache();
        nostrblue_wallets_ui::stores::cashu::offline_receive::clear_pending_offline_tokens();
        nostrblue_wallets_ui::stores::cashu::signals::reset_wallet_state();
    }
    #[cfg(feature = "scruple")]
    nostrblue_wallets_ui::stores::scruple::reset_scruple_state();
    #[cfg(feature = "bch")]
    nostrblue_wallets_ui::stores::bch::reset_bch_state();
    #[cfg(feature = "spark")]
    nostrblue_wallets_ui::stores::spark::reset_spark_state();
}

/// The unified preference blobs' markers: the applied and the self-published
/// event ids (the dedup guard in `apply::apply_if_newer` and the
/// phantom-decrypt skip) and the load states. Left in place, the next
/// account's blob was skipped as not newer than the previous account's event.
fn reset_user_prefs_markers() {
    use crate::stores::user_prefs;
    *user_prefs::USER_PREFS_EVENT_ID.write() = None;
    *user_prefs::USER_PREFS_CREATED_AT.write() = None;
    *user_prefs::LAST_PUBLISHED_EVENT_ID.write() = None;
    *user_prefs::USER_PREFS_STATE.write() = Nip78LoadState::default();
    *user_prefs::MOSTRO_PREFS_EVENT_ID.write() = None;
    *user_prefs::MOSTRO_PREFS_CREATED_AT.write() = None;
    *user_prefs::LAST_PUBLISHED_MOSTRO_EVENT_ID.write() = None;
    *user_prefs::MOSTRO_PREFS_LOAD_STATE.write() = Nip78LoadState::default();
    user_prefs::clear_recent_published_ids();
    user_prefs::blob::clear_preserved_disabled_fields();
}

/// Content that belongs to the account: the stories rail, the account's own
/// posts inserted in the feeds as pending, the emoji list, the private-relay
/// list, podcast subscriptions, web bookmarks, radio favorites and the group
/// membership/muted/pinned state.
fn reset_per_account_content() {
    crate::stores::stories_store::reset();
    crate::stores::close_friends_store::reset_memory();
    crate::feeds::cache::clear_optimistic_feed_items();
    crate::stores::ui::emoji_store::reset_custom_emojis();
    crate::stores::draft_store::reset();
    crate::stores::content::scheduled_posts::reset_account_state();
    crate::stores::social::marmot_store::reset();
    crate::stores::social::spaces_inbox_bridge::reset();
    crate::stores::social::unified_messages::reset();
    crate::stores::onboarding::reset();
    crate::routes::home::types::reset_home_feed_session();
    // Root-crate stores mutated from `main.wasm` (`UserPrefsBlob`, `Explore`,
    // `PinSaveButton`, `ShareIntake`, rich-content cards) must always reset on
    // logout even when their deferred `extras_split` chunk never mounted.
    crate::stores::fitness_store::reset_account_state();
    crate::stores::dvm_store::reset_account_state();
    crate::stores::webbookmarks::reset();
    crate::stores::social::pin_boards_store::clear_cache();
    crate::stores::recipe_store::clear_cache();
    crate::stores::kitchen_store::clear_kitchen_state();
    crate::stores::ui::search_history::clear_memory();
    crate::stores::ui::mention_mru::clear_memory();
    crate::stores::media::gif_store::reset_account_state();
    #[cfg(feature = "chess")]
    {
        *crate::stores::chess::lobby_state::CHESS_LOBBY.write() =
            crate::stores::chess::lobby_state::ChessLobbyState::default();
    }
    #[cfg(feature = "places")]
    {
        nostrblue_events_places::stores::deflock_store::reset_account_state();
        nostrblue_events_places::stores::places_store::reset_account_state();
    }
}

/// Caches that hold the previous account's data: shop, DMs, search results,
/// calendar, profiles, repost originals, the code/recipe/citation/wiki/
/// publication/pinboards/directory/Bible/Quran stores, and the nest room
/// (a nest viewer that outlives the logout must not keep running its room
/// tasks under the signed-out state; its own unmount reset is idempotent).
fn reset_caches() {
    use crate::stores::entity_store::EntityStoreExt;
    crate::stores::map_store::clear();
    crate::stores::dms::clear_caches();
    crate::stores::social::ots_store::OTS_VERDICT_STORE.resolve().clear_entries();
    crate::stores::ui::search_results_cache::invalidate_all();
    crate::stores::profiles::clear_cache();
    crate::services::payments::lnurl::clear_lnurl_pubkey_cache();
    crate::feeds::repost_hydration::clear_hydration_exhaustion_all();
    crate::components::viewers::profile_viewer::clear_repost_originals();
}

/// UI state tied to the account leaving: a pending password prompt (it holds
/// an ncryptsec), and the Google Drive backup flow on the platforms that have
/// it.
fn reset_platform_and_prompt_state() {
    *crate::stores::auth_store::PASSWORD_PROMPT.write() =
        crate::stores::auth_store::PasswordPromptState::default();
    crate::stores::media::close_lightbox();
    nostrblue_core::stores::ui::clear_pending_group_invite();
    *crate::stores::ui::back_navigation::PENDING_CREATE_MODAL.write() = None;
    *crate::stores::ui::back_navigation::ACCOUNT_SWITCHER_OPEN.write() = false;
    if !crate::stores::auth_store::should_preserve_staged_share_on_reset() {
        use crate::stores::ui::incoming_share;
        let dropped_share = incoming_share::PENDING_INCOMING_SHARE.write().take();
        #[cfg(feature = "mobile_platform")]
        if let Some(payload) = dropped_share
            && let incoming_share::IncomingShareOrigin::AndroidBatch(batch_id) = payload.origin
        {
            crate::platform::android_intents::cleanup_staged_share_batch(&batch_id);
        }
        #[cfg(not(feature = "mobile_platform"))]
        let _ = dropped_share;
        *incoming_share::PENDING_SHARE_SEED.write() = None;
    }
    *nostrblue_core::lifecycle::CART_DRAWER_OPEN.write() = false;
    *nostrblue_core::lifecycle::LIVE_MINI_PLAYER_ACTIVE.write() = false;
    *nostrblue_core::lifecycle::AUDIO_PLAYER_CHROME.write() =
        nostrblue_core::lifecycle::AudioPlayerChrome::default();
    *nostrblue_core::lifecycle::PLAYBACK_SNAPSHOT.write() =
        nostrblue_core::lifecycle::PlaybackSnapshot::default();
    *nostrblue_core::lifecycle::MOSTRO_ACTIVATED.write() = false;
    *nostrblue_core::lifecycle::MOSTRO_UNREAD_TOTAL.write() = 0;
    *nostrblue_core::lifecycle::MOSTRO_HAS_BLOCKERS.write() = false;
    *nostrblue_core::lifecycle::NEST_ROOM_ACTIVE.write() = false;
    nostrblue_core::stores::call_store::reset_call_signals_in_memory();
    nostrblue_core::stores::bolt12_store::reset_bolt12_store();
    *nostrblue_core::lifecycle::ACTIVE_QUICK_AI_CONTEXT.write() = None;
    nostrblue_core::lifecycle::clear_pending_commerce_rumors();
    nostrblue_core::lifecycle::set_main_prefs_settled(false);
    #[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
    {
        *crate::stores::auth_store::GOOGLE_BACKUP_STATE.write() =
            crate::services::cloud_backup::GoogleBackupState::Idle;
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
    relay::set_search_relays_user_configured(false);
    relay::set_favorite_relays_user_configured(false);
}

/// Delete all persistent per-account decrypted caches and storage keys on
/// logout so private user data never lingers in plaintext storage (`D9`).
fn delete_per_pubkey_cache_keys(pubkey: &str) {
    let pk_lower = pubkey.trim().to_ascii_lowercase();
    let _ = crate::platform::storage::delete(&format!("cashu_terms_accepted/{pubkey}"));
    let _ = crate::platform::storage::delete(&format!("cashu_terms_accepted/{pk_lower}"));
    let _ = crate::platform::storage::delete(&format!("scruple_terms_accepted/{pubkey}"));
    let _ = crate::platform::storage::delete(&format!("scruple_terms_accepted/{pk_lower}"));
    let _ = crate::platform::storage::delete(&format!("bch_terms_accepted/{pubkey}"));
    let _ = crate::platform::storage::delete(&format!("bch_terms_accepted/{pk_lower}"));
    let _ = crate::platform::storage::delete(&format!("spark_terms_accepted/{pubkey}"));
    let _ = crate::platform::storage::delete(&format!("spark_terms_accepted/{pk_lower}"));
    for prefix in [PREFS_CACHE_PREFIX, MOSTRO_PREFS_CACHE_PREFIX] {
        let _ = crate::platform::storage::delete(&format!("{prefix}{pubkey}"));
        let _ = crate::platform::storage::delete(&format!("{prefix}{pk_lower}"));
    }
    let _ = crate::platform::storage::delete(&format!("pc20_favorites_floor/{pubkey}"));
    crate::stores::stories_store::receipts::clear(pubkey);
    crate::stores::stories_store::seen::clear_storage(pubkey);
    crate::stores::close_friends_store::clear_storage(pubkey);
    if !pk_lower.is_empty() {
        let _ = crate::platform::storage::delete(&format!(
            "nostr_blue_broken_videos_v1/{pk_lower}"
        ));
        let _ = crate::platform::storage::delete(&format!(
            "nostr_blue_video_watch_pos_v1/{pk_lower}"
        ));
        let _ = crate::platform::storage::delete(&format!(
            "nostr_blue_verts_seen_v1/{pk_lower}"
        ));
        let _ = crate::platform::storage::delete(&format!(
            "nostr_blue_verts_resume_v1/{pk_lower}"
        ));
    }
    crate::stores::notifications::clear_checked_at_storage(pubkey);
    #[cfg(feature = "scripture")]
    {
        if !pk_lower.is_empty() {
            for prefix in [
                "nostr_blue_bible_favorite_translations",
                "nostr_blue_bible_last_position",
                "nostr_blue_bible_recent_positions_v1",
                "nostr_blue_quran_favorite_editions",
                "nostr_blue_quran_last_position",
                "nostr_blue_quran_recent_positions_v1",
            ] {
                let _ = crate::platform::storage::delete(&format!("{prefix}/{pk_lower}"));
            }
            let _ = crate::platform::storage::delete(&format!(
                "nostr_blue_faith_private_highlights_{pk_lower}"
            ));
        }
    }
    // Decrypted private NIP-78 offline mirrors (kitchen, recipe keepers, trip companion,
    // scheduled posts, DM prefs/read state, NIP-29 admin cache, NIP-OA attestation).
    for key in [
        format!("nostrblue_code_settings_{pubkey}"),
        format!("nostrblue_code_settings_{pk_lower}"),
        format!("nostr_blue_blossom_servers/{pk_lower}"),
        format!("nostrblue_kitchen_grocery_v1:{pubkey}"),
        format!("nostrblue_kitchen_grocery_v1:{pk_lower}"),
        format!("nostrblue_kitchen_pantry_v1:{pubkey}"),
        format!("nostrblue_kitchen_pantry_v1:{pk_lower}"),
        format!("nostrblue_kitchen_mealplan_v1:{pubkey}"),
        format!("nostrblue_kitchen_mealplan_v1:{pk_lower}"),
        format!("nostrblue_kitchen_keepers_v1:{pubkey}"),
        format!("nostrblue_kitchen_keepers_v1:{pk_lower}"),
        format!("nostrblue_travel_passport_v1:{pubkey}"),
        format!("nostrblue_travel_passport_v1:{pk_lower}"),
        format!("nostr_blue_scheduled_posts_{pubkey}"),
        format!("nostr_blue_scheduled_posts_{pk_lower}"),
        format!("nostr_blue_scheduled_tombstones_{pubkey}"),
        format!("nostr_blue_scheduled_tombstones_{pk_lower}"),
        format!("nb_dm_last_read_v1:{pk_lower}"),
        format!("nb_dm_prefs_v1:{pk_lower}"),
        format!("nostr_blue_group_admins_v2_{pk_lower}"),
        format!("nostrblue_nip_oa_att_v1:{pk_lower}"),
        format!("nostr_blue_bch_verified_tips_{pk_lower}"),
        format!("nostr.blue/article_progress/{pubkey}"),
        format!("nostr.blue/article_progress/{pk_lower}"),
        format!("nostr_blue_places_location:{pk_lower}"),
        format!("nostr_blue_places_city:{pk_lower}"),
    ] {
        let _ = crate::platform::storage::delete(&key);
    }
    if !pk_lower.is_empty() {
        for key in [
            format!("nostr_blue_scruple_blocked_quotes_{pk_lower}"),
            format!("nostr_blue_scruple_paid_deposits_{pk_lower}"),
            format!("nostr_blue_unsent_scruple_tips_{pk_lower}"),
            format!("nostr_blue_scruple_tip_cursor_{pk_lower}"),
            format!("nostr_blue_scruple_verified_cms_{pk_lower}"),
            format!("nostr_blue_scruple_claimed_cms_{pk_lower}"),
            format!("nostr_blue_scruple_pending_tips_{pk_lower}"),
            format!("nostr_blue_scruple_restore_commit_{pk_lower}"),
            format!("wallet_balances_v1/{pk_lower}"),
            format!("clink_offer_payees_v1/{pk_lower}"),
        ] {
            let _ = crate::platform::storage::delete(&key);
        }
    }
    let _ = crate::platform::storage::delete_by_prefix(&format!("nostrblue_trip_pad_v1:{pubkey}:"));
    if pk_lower != pubkey {
        let _ =
            crate::platform::storage::delete_by_prefix(&format!("nostrblue_trip_pad_v1:{pk_lower}:"));
    }
}

// ─── The classification of every global signal ──────────────────────────
//
// Two lists, and every `Signal::global` static in the crate is on exactly
// one of them; a test scans the sources to check. A new static therefore
// cannot appear without a decision being recorded here: the logout path
// clears it (and the test checks that the file named for it really writes
// it), or it does not, on the record.
//
// The first list was derived by following what the logout path executes —
// the registry above, `auth_store::logout`, `clear_auth` and
// `signer::clear_signer`, and what those call — two ways: every call a
// reset-named function makes (which catches a signal cleared through a
// parameter), and every call at all, keeping only clearing writes (which
// catches a signal cleared behind a helper whose name says nothing). What
// only one of the two found was read by hand. Two signals the second walk
// turned up were left off on purpose: `PUBLISH_NOTICES` and `RELAY_CONNECTED`
// are written while the logout path runs (a notice is pushed; the relay
// readiness check empties its set), not cleared by it.
//
// The second list is everything else. Account scope cannot be read off a
// name, so it was gone through once, by what writes each signal — which is
// what turned up the ones that were account-scoped and not cleared: the
// Mostro creation ledger (merged into the next account's ledger), the
// publish queue (the next account's session published the previous
// account's signed, undelivered events), the emoji list (the next account's
// first toggle republished it), the wallet's counter backups, the feeds'
// optimistic inserts and the story-receipt dropped count. All cleared now.
// What is known to remain there: caches of public data (profiles, relay
// metadata, prices, maps), device-level settings and UI state, lifecycle
// flags, version counters, and state that is bearer rather than account
// state (ecash received while signed out). When you check one and find it
// account-scoped: clear it in the registry above and move it to the first
// list.
//
// Not covered: a plain `static` cache (a lock, an atomic) is not a signal
// and is on neither list; the registry test names the ones it checks.

/// Statics the logout path clears: the file that declares the signal, the
/// signal, and a file whose logout-path code writes it.
#[cfg(test)]
const CLEARED_AT_LOGOUT: &[(&str, &str, &str)] = &[
    ("components/viewers/profile_viewer.rs", "REPOST_ORIGINALS", "components/viewers/profile_viewer.rs"),
    ("crates/core/src/hooks/use_global_interaction.rs", "INTERACTION_REGISTRY", "crates/core/src/hooks/use_global_interaction.rs"),
    ("crates/core/src/hooks/use_viewport_engagement.rs", "ENGAGED_IDS", "crates/core/src/hooks/use_viewport_engagement.rs"),
    ("crates/audio/src/stores/audio/music_library.rs", "MUSIC_LIBRARY", "crates/audio/src/stores/audio/music_library.rs"),
    ("crates/audio/src/stores/audio/podcast_favorites.rs", "PC20_FAVORITES", "crates/audio/src/stores/audio/podcast_favorites.rs"),
    ("crates/audio/src/stores/audio/podcast_subscription.rs", "PODCAST_SUBS", "crates/audio/src/stores/audio/podcast_subscription.rs"),
    ("crates/audio/src/stores/audio/radio_favorites.rs", "RADIO_FAVORITES", "crates/audio/src/stores/audio/radio_favorites.rs"),
    ("stores/dvm_store.rs", "DVM_FEED_ERROR", "stores/dvm_store.rs"),
    ("stores/dvm_store.rs", "DVM_FEED_EVENTS", "stores/dvm_store.rs"),
    ("stores/dvm_store.rs", "DVM_FEED_LOADING", "stores/dvm_store.rs"),
    ("stores/dvm_store.rs", "DVM_FEED_STATUS", "stores/dvm_store.rs"),
    ("stores/dvm_store.rs", "FAVORITE_DVMS", "stores/dvm_store.rs"),
    ("stores/dvm_store.rs", "SELECTED_DVM_PROVIDER", "stores/dvm_store.rs"),
    ("crates/audio/src/stores/audio/v4v_stream.rs", "V4V_STREAM", "crates/audio/src/stores/audio/v4v_stream.rs"),
    ("crates/core/src/stores/auth_store/mod.rs", "AUTH_STATE", "crates/core/src/stores/auth_store/mod.rs"),
    ("crates/core/src/stores/auth_store/mod.rs", "GOOGLE_BACKUP_STATE", "stores/account_reset.rs"),
    ("crates/core/src/stores/auth_store/mod.rs", "KEYS", "crates/core/src/stores/auth_store/session.rs"),
    ("crates/core/src/stores/auth_store/mod.rs", "PASSWORD_PROMPT", "stores/account_reset.rs"),
    ("crates/faith/src/stores/bible_store.rs", "ALL_TRANSLATIONS", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/bible_store.rs", "BIBLE_STORE_INITIALIZED", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/bible_store.rs", "CURRENT_BOOKS", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/bible_store.rs", "CURRENT_CHAPTER_HIGHLIGHTS", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/bible_store.rs", "CURRENT_TRANSLATION", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/bible_store.rs", "DOWNLOADED_TRANSLATIONS", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/bible_store.rs", "DOWNLOAD_IN_PROGRESS", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/bible_store.rs", "FAVORITE_TRANSLATIONS", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/bible_store.rs", "GROUPED_TRANSLATIONS", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/bible_store.rs", "LAST_POSITION", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/bible_store.rs", "RECENT_POSITIONS", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/bible_store.rs", "LATEST_REQUESTED_HIGHLIGHT_URL", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/bible_store.rs", "LATEST_REQUESTED_TRANSLATION", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/bible_store.rs", "LOADING_BOOKS", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/bible_store.rs", "LOADING_TRANSLATIONS", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/bible_store.rs", "TRANSLATIONS", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/bible_store.rs", "USER_HIGHLIGHTS", "crates/faith/src/stores/bible_store.rs"),
    ("crates/faith/src/stores/faith_store.rs", "PRIVATE_HIGHLIGHTS", "crates/faith/src/stores/faith_store.rs"),
    ("crates/faith/src/stores/faith_store.rs", "PRIVATE_HIGHLIGHTS_LOADED", "crates/faith/src/stores/faith_store.rs"),
    ("crates/faith/src/stores/faith_store.rs", "PRIVATE_HIGHLIGHTS_SYNCING", "crates/faith/src/stores/faith_store.rs"),
    ("crates/core/src/stores/bookmarks.rs", "BOOKMARKED_EVENTS", "crates/core/src/stores/bookmarks.rs"),
    ("crates/core/src/stores/bookmarks.rs", "BOOKMARKED_PRIVATE_SET", "crates/core/src/stores/bookmarks.rs"),
    ("crates/core/src/stores/bookmarks.rs", "BOOKMARKED_SET", "crates/core/src/stores/bookmarks.rs"),
    ("crates/events-places/src/stores/calendar_store/mod.rs", "AVAILABILITY_BLOCK_REGISTRY", "crates/events-places/src/stores/calendar_store/mod.rs"),
    ("crates/events-places/src/stores/calendar_store/mod.rs", "AVAILABILITY_TEMPLATE_REGISTRY", "crates/events-places/src/stores/calendar_store/mod.rs"),
    ("crates/events-places/src/stores/calendar_store/mod.rs", "CALENDAR_COLLECTION_REGISTRY", "crates/events-places/src/stores/calendar_store/mod.rs"),
    ("crates/events-places/src/stores/calendar_store/mod.rs", "CALENDAR_DATA_VERSION", "crates/events-places/src/stores/calendar_store/mod.rs"),
    ("crates/events-places/src/stores/calendar_store/mod.rs", "CALENDAR_EVENT_REGISTRY", "crates/events-places/src/stores/calendar_store/mod.rs"),
    ("crates/events-places/src/stores/calendar_store/mod.rs", "EVENT_RSVPS_REGISTRY", "crates/events-places/src/stores/calendar_store/mod.rs"),
    ("crates/events-places/src/stores/calendar_store/mod.rs", "EXTERNAL_ICS_EVENTS_REGISTRY", "crates/events-places/src/stores/calendar_store/mod.rs"),
    ("crates/events-places/src/stores/calendar_store/mod.rs", "LIVE_EVENT_REGISTRY", "crates/events-places/src/stores/calendar_store/mod.rs"),
    ("crates/events-places/src/stores/calendar_store/mod.rs", "MY_RSVP_REGISTRY", "crates/events-places/src/stores/calendar_store/mod.rs"),
    ("crates/wallets-ui/src/stores/cashu/nutzap_signals.rs", "MY_NUTZAP_INFO", "crates/wallets-ui/src/stores/cashu/nutzap_signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/nutzap_signals.rs", "NUTZAP_AUTO_REDEEM", "crates/wallets-ui/src/stores/cashu/nutzap_signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/nutzap_signals.rs", "NUTZAP_ENABLED", "crates/wallets-ui/src/stores/cashu/nutzap_signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/nutzap_signals.rs", "NUTZAP_SUBSCRIPTION_ACTIVE", "crates/wallets-ui/src/stores/cashu/nutzap_signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/nutzap_signals.rs", "PENDING_NUTZAPS", "crates/wallets-ui/src/stores/cashu/nutzap_signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "ACTIVE_OPERATIONS", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "ACTIVE_TRANSACTIONS", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "COUNTER_BACKUPS", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "IN_FLIGHT_MELT_REQUESTS", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "IN_FLIGHT_SEND_REQUESTS", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "MELT_PROGRESS", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "MINT_CAPABILITIES", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "MINT_OPERATION_LOCK", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "PAYMENT_REQUEST_PROGRESS", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "PENDING_MELT_QUOTES", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "PENDING_MINT_QUOTES", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "PENDING_NOSTR_EVENTS", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "SEED_RECOVERY_IN_PROGRESS", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "SEED_RECOVERY_STATUS", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "SYNC_STATE", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "TERMS_ACCEPTED", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "TRANSFER_PROGRESS", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "WALLET_HISTORY", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "WALLET_STATE", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "WALLET_STATUS", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/signals.rs", "WALLET_TOKENS", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/wallets-ui/src/stores/cashu/offline_receive.rs", "PENDING_OFFLINE_TOKENS", "crates/wallets-ui/src/stores/cashu/offline_receive.rs"),
    ("crates/wallets-ui/src/stores/cashu_cdk_bridge.rs", "WALLET_ENGINE_READY", "crates/wallets-ui/src/stores/cashu_cdk_bridge.rs"),
    ("crates/wallets-ui/src/stores/cashu_cdk_bridge.rs", "WALLET_BALANCES", "crates/wallets-ui/src/stores/cashu/signals.rs"),
    ("crates/knowledge-base/src/stores/citation_store.rs", "CITATION_STORE_INITIALIZED", "crates/knowledge-base/src/stores/citation_store.rs"),
    ("crates/knowledge-base/src/stores/citation_store.rs", "USER_CITATIONS", "crates/knowledge-base/src/stores/citation_store.rs"),
    ("crates/code/src/stores/code_store.rs", "CODE_PREFS", "crates/code/src/stores/code_store.rs"),
    ("crates/code/src/stores/code_store.rs", "STARRED_REPOS", "crates/code/src/stores/code_store.rs"),
    ("crates/code/src/stores/code_store.rs", "WATCHED_REPOS", "crates/code/src/stores/code_store.rs"),
    ("crates/code/src/stores/grasp_servers.rs", "GRASP_SERVERS", "crates/code/src/stores/grasp_servers.rs"),
    ("crates/code/src/stores/grasp_servers.rs", "USER_GRASP_RELAYS", "crates/code/src/stores/grasp_servers.rs"),
    ("crates/core/src/stores/content/draft_store.rs", "PRIVATE_RELAYS", "crates/core/src/stores/content/draft_store.rs"),
    ("crates/core/src/stores/content/draft_store.rs", "PRIVATE_RELAYS_LOADED", "crates/core/src/stores/content/draft_store.rs"),
    ("stores/content/kitchen_store.rs", "GROCERY_LIST", "stores/content/kitchen_store.rs"),
    ("stores/content/kitchen_store.rs", "KITCHEN_HYDRATED", "stores/content/kitchen_store.rs"),
    ("stores/content/kitchen_store.rs", "MEAL_PLAN", "stores/content/kitchen_store.rs"),
    ("stores/content/kitchen_store.rs", "PANTRY_INVENTORY", "stores/content/kitchen_store.rs"),
    ("stores/content/recipe_store.rs", "KITCHEN_KEEPERS", "stores/content/recipe_store.rs"),
    ("stores/content/recipe_store.rs", "KITCHEN_KEEPERS_HYDRATED", "stores/content/recipe_store.rs"),
    ("stores/content/scheduled_posts.rs", "SCHEDULED_POSTS_VERSION", "stores/content/scheduled_posts.rs"),
    ("crates/knowledge-base/src/stores/wiki_store.rs", "WIKI_CACHE_REVISION", "crates/knowledge-base/src/stores/wiki_store.rs"),
    ("crates/knowledge-base/src/stores/wiki_store.rs", "WIKI_PREFERRED_AUTHORS", "crates/knowledge-base/src/stores/wiki_store.rs"),
    ("crates/knowledge-base/src/stores/wiki_store.rs", "WIKI_USER_RELAYS", "crates/knowledge-base/src/stores/wiki_store.rs"),
    ("stores/close_friends_store/mod.rs", "CLOSE_FRIENDS_INTERACTIONS", "stores/close_friends_store/mod.rs"),
    ("stores/close_friends_store/mod.rs", "CLOSE_FRIENDS_MEMBERS", "stores/close_friends_store/mod.rs"),
    ("stores/close_friends_store/mod.rs", "CLOSE_FRIENDS_POSTS", "stores/close_friends_store/mod.rs"),
    ("stores/close_friends_store/mod.rs", "CLOSE_FRIENDS_REVISION", "stores/close_friends_store/mod.rs"),
    ("stores/close_friends_store/mod.rs", "CLOSE_FRIENDS_STORIES", "stores/close_friends_store/mod.rs"),
    ("stores/close_friends_store/mod.rs", "CLOSE_FRIENDS_SYNC_STATE", "stores/close_friends_store/mod.rs"),
    ("crates/knowledge-base/src/stores/directory_store.rs", "BOOKSHELF_DIRECTORY", "crates/knowledge-base/src/stores/directory_store.rs"),
    ("crates/knowledge-base/src/stores/directory_store.rs", "DIRECTORY_STORE_INITIALIZED", "crates/knowledge-base/src/stores/directory_store.rs"),
    ("crates/core/src/stores/edit_cache.rs", "EDIT_REGISTRY", "crates/core/src/stores/edit_cache.rs"),
    ("feeds/cache.rs", "OPTIMISTIC_FEED_INSERTS", "feeds/cache.rs"),
    ("routes/home/types.rs", "ACTIVE_HOME_FEED", "routes/home/types.rs"),
    ("routes/home/types.rs", "HOME_OPEN_FEED_WOT_ONLY", "routes/home/types.rs"),
    ("routes/photos/loader.rs", "PHOTOS_OPEN_FEED_WOT_ONLY", "routes/photos/loader.rs"),
    ("crates/knowledge-base/src/routes/articles/home/feed_loader.rs", "ARTICLES_OPEN_FEED_WOT_ONLY", "crates/knowledge-base/src/routes/articles/home/feed_loader.rs"),
    ("crates/core/src/stores/event_cache.rs", "ADDRESSABLES", "crates/core/src/stores/event_cache.rs"),
    ("crates/core/src/stores/event_cache.rs", "DELETED_COORDINATES", "crates/core/src/stores/event_cache.rs"),
    ("crates/core/src/stores/event_cache.rs", "DELETED_EVENTS", "crates/core/src/stores/event_cache.rs"),
    ("crates/core/src/stores/event_cache.rs", "NOTES", "crates/core/src/stores/event_cache.rs"),
    ("crates/core/src/stores/event_cache.rs", "VANISHED_AUTHORS", "crates/core/src/stores/event_cache.rs"),
    ("crates/core/src/stores/list_backup_guard.rs", "LIST_BACKUP_VERSION", "crates/core/src/stores/list_backup_guard.rs"),
    ("crates/core/src/stores/list_backup_guard.rs", "LIST_CONFLICT_ALERTS", "crates/core/src/stores/list_backup_guard.rs"),
    ("crates/core/src/stores/media/blossom_payment.rs", "ANSWERED_PROMPTS", "crates/core/src/stores/media/blossom_payment.rs"),
    ("crates/core/src/stores/media/blossom_payment.rs", "BLOSSOM_PAYMENT_PROMPT", "crates/core/src/stores/media/blossom_payment.rs"),
    ("crates/core/src/stores/media/blossom_store/inventory.rs", "LAST_FETCH_TIME", "crates/core/src/stores/media/blossom_store/mod.rs"),
    ("crates/core/src/stores/media/blossom_store/inventory.rs", "MEDIA_ERROR", "crates/core/src/stores/media/blossom_store/mod.rs"),
    ("crates/core/src/stores/media/blossom_store/inventory.rs", "MEDIA_ITEMS", "crates/core/src/stores/media/blossom_store/mod.rs"),
    ("crates/core/src/stores/media/blossom_store/inventory.rs", "MEDIA_LOADING", "crates/core/src/stores/media/blossom_store/mod.rs"),
    ("crates/core/src/stores/media/blossom_store/mod.rs", "BLOSSOM_PREFS", "crates/core/src/stores/media/blossom_store/mod.rs"),
    ("crates/core/src/stores/media/blossom_store/mod.rs", "MEDIA_OPTIMIZATION_ENABLED", "crates/core/src/stores/media/blossom_store/mod.rs"),
    ("crates/core/src/stores/media/blossom_store/references.rs", "REFERENCED_BLOBS", "crates/core/src/stores/media/blossom_store/mod.rs"),
    ("crates/core/src/stores/media/blossom_store/servers.rs", "BLOSSOM_SERVERS", "crates/core/src/stores/media/blossom_store/mod.rs"),
    ("crates/core/src/stores/media/blossom_store/servers.rs", "BLOSSOM_SERVERS_REMOTE_FOUND", "crates/core/src/stores/media/blossom_store/mod.rs"),
    ("crates/core/src/stores/media/blossom_store/servers.rs", "SERVER_HEALTH", "crates/core/src/stores/media/blossom_store/mod.rs"),
    ("crates/core/src/stores/media/blossom_store/servers.rs", "SERVERS_LOADED", "crates/core/src/stores/media/blossom_store/mod.rs"),
    ("crates/core/src/stores/media/blossom_store/sync_queue.rs", "BLOSSOM_SYNC_QUEUE", "crates/core/src/stores/media/blossom_store/sync_queue.rs"),
    ("crates/mostro-ui/src/stores/mostro/admin_keys.rs", "ADMIN_KEYS", "crates/mostro-ui/src/stores/mostro/admin_keys.rs"),
    ("crates/mostro-ui/src/stores/mostro/chat_read_state.rs", "CHAT_TOTAL_UNREAD", "crates/mostro-ui/src/stores/mostro/chat_read_state.rs"),
    ("crates/mostro-ui/src/stores/mostro/chat_read_state.rs", "CHAT_UNREAD_BY_HISTORY", "crates/mostro-ui/src/stores/mostro/chat_read_state.rs"),
    ("crates/mostro-ui/src/stores/mostro/chat_read_state.rs", "CHAT_UNREAD_VERSION", "crates/mostro-ui/src/stores/mostro/chat_read_state.rs"),
    ("crates/mostro-ui/src/stores/mostro/creation_ledger.rs", "CREATION_LEDGER", "crates/mostro-ui/src/stores/mostro/creation_ledger.rs"),
    ("crates/mostro-ui/src/stores/mostro/creation_ledger.rs", "CREATION_LEDGER_VERSION", "crates/mostro-ui/src/stores/mostro/creation_ledger.rs"),
    ("crates/mostro-ui/src/stores/mostro/deeplink.rs", "PENDING_DAEMON_SWITCH_PROMPT", "crates/mostro-ui/src/stores/mostro/deeplink.rs"),
    ("crates/mostro-ui/src/stores/mostro/dispute_store.rs", "DISPUTES", "crates/mostro-ui/src/stores/mostro/dispute_store.rs"),
    ("crates/mostro-ui/src/stores/mostro/health_store.rs", "DAEMON_HEALTH", "crates/mostro-ui/src/stores/mostro/health_store.rs"),
    ("crates/mostro-ui/src/stores/mostro/keys.rs", "MOSTRO_KEYS", "crates/mostro-ui/src/stores/mostro/keys.rs"),
    ("crates/mostro-ui/src/stores/mostro/keys.rs", "MOSTRO_KEYS_VERSION", "crates/mostro-ui/src/stores/mostro/keys.rs"),
    ("crates/mostro-ui/src/stores/mostro/keys.rs", "MOSTRO_PRIVACY_MODE", "crates/mostro-ui/src/stores/mostro/keys.rs"),
    ("crates/mostro-ui/src/stores/mostro/mod.rs", "ACTIVE_TRADE_CHAT_CHANNEL", "crates/mostro-ui/src/stores/mostro/mod.rs"),
    ("crates/mostro-ui/src/stores/mostro/mod.rs", "ACTIVE_TRADE_VIEW_ID", "crates/mostro-ui/src/stores/mostro/mod.rs"),
    ("crates/mostro-ui/src/stores/mostro/mod.rs", "MOSTRO_BACKGROUND_TOASTS", "crates/mostro-ui/src/stores/mostro/mod.rs"),
    ("crates/mostro-ui/src/stores/mostro/mod.rs", "MOSTRO_OVERLAY_DISMISS_NONCE", "crates/mostro-ui/src/stores/mostro/mod.rs"),
    ("crates/mostro-ui/src/stores/mostro/mod.rs", "MOSTRO_OVERLAY_OPEN_COUNT", "crates/mostro-ui/src/stores/mostro/mod.rs"),
    ("crates/mostro-ui/src/stores/mostro/mod.rs", "TRADE_UNREAD", "crates/mostro-ui/src/stores/mostro/mod.rs"),
    ("crates/mostro-ui/src/stores/mostro/nip78.rs", "P2P_TERMS_ACCEPTED", "crates/mostro-ui/src/stores/mostro/nip78.rs"),
    ("crates/mostro-ui/src/stores/mostro/nip78.rs", "P2P_TERMS_VERSION_ACCEPTED", "crates/mostro-ui/src/stores/mostro/nip78.rs"),
    ("crates/mostro-ui/src/stores/mostro/node_config.rs", "KNOWN_DAEMONS", "crates/mostro-ui/src/stores/mostro/node_config.rs"),
    ("crates/mostro-ui/src/stores/mostro/node_config.rs", "MOSTRO_NODE_CONFIG", "crates/mostro-ui/src/stores/mostro/node_config.rs"),
    ("crates/mostro-ui/src/stores/mostro/node_config.rs", "MOSTRO_NODE_INFO", "crates/mostro-ui/src/stores/mostro/node_config.rs"),
    ("crates/mostro-ui/src/stores/mostro/notification_store.rs", "NOTIFICATIONS", "crates/mostro-ui/src/stores/mostro/notification_store.rs"),
    ("crates/mostro-ui/src/stores/mostro/pending_retry.rs", "PENDING_TRADE_RETRY", "crates/mostro-ui/src/stores/mostro/pending_retry.rs"),
    ("crates/mostro-ui/src/stores/mostro/ratings.rs", "RATINGS", "crates/mostro-ui/src/stores/mostro/ratings.rs"),
    ("crates/mostro-ui/src/stores/mostro/reputation_portability.rs", "SAVED_ATTESTATIONS", "crates/mostro-ui/src/stores/mostro/reputation_portability.rs"),
    ("crates/mostro-ui/src/stores/mostro/restore.rs", "OWN_REPUTATION", "crates/mostro-ui/src/stores/mostro/restore.rs"),
    ("crates/mostro-ui/src/stores/mostro/restore.rs", "RESTORE_STATE", "crates/mostro-ui/src/stores/mostro/restore.rs"),
    ("crates/mostro-ui/src/stores/mostro/solver_dms.rs", "SOLVER_DISPUTE_INFO_MAP", "crates/mostro-ui/src/stores/mostro/solver_dms.rs"),
    ("crates/mostro-ui/src/stores/mostro/solver_dms.rs", "SOLVER_DMS", "crates/mostro-ui/src/stores/mostro/solver_dms.rs"),
    ("crates/mostro-ui/src/stores/mostro/trade_store.rs", "TRADES", "crates/mostro-ui/src/stores/mostro/trade_store.rs"),
    ("crates/mostro-ui/src/stores/mostro/trade_store.rs", "TRADE_REGISTRY", "crates/mostro-ui/src/stores/mostro/trade_store.rs"),
    ("crates/mostro-ui/src/stores/mostro/trade_store.rs", "TRADES_LIST_VERSION", "crates/mostro-ui/src/stores/mostro/trade_store.rs"),
    ("services/nsite/broker.rs", "PENDING_NSITE_CONSENT", "services/nsite/broker.rs"),
    ("crates/core/src/stores/nostr_client/signals.rs", "HAS_SIGNER", "crates/core/src/stores/nostr_client/mod.rs"),
    ("crates/core/src/stores/nostr_client/signals.rs", "MUTE_BLOCK_INVALIDATE", "crates/core/src/stores/nostr_client/signals.rs"),
    ("crates/core/src/stores/nostr_client/signals.rs", "MUTE_LIST_CACHE", "crates/core/src/stores/nostr_client/signals.rs"),
    ("crates/core/src/stores/nostr_client/signals.rs", "NOSTR_CLIENT", "crates/core/src/stores/nostr_client/signals.rs"),
    ("stores/notification_event_cache.rs", "NOTIFICATION_EVENT_CACHE", "stores/notification_event_cache.rs"),
    ("stores/nsite/manifests.rs", "NSITE_MANIFESTS", "stores/nsite/mod.rs"),
    ("stores/nsite/pinned.rs", "NSITE_PREFS", "stores/nsite/mod.rs"),
    ("stores/nsite/prefetch.rs", "SITE_CACHE_STATUS", "stores/nsite/mod.rs"),
    ("stores/nsite/prefetch.rs", "SITE_ICON_CACHE", "stores/nsite/mod.rs"),
    ("crates/core/src/stores/nwc_store.rs", "NWC_BALANCE", "crates/core/src/stores/nwc_store.rs"),
    ("crates/core/src/stores/nwc_store.rs", "NWC_CLIENT", "crates/core/src/stores/nwc_store.rs"),
    ("crates/core/src/stores/nwc_store.rs", "NWC_INFO", "crates/core/src/stores/nwc_store.rs"),
    ("crates/core/src/stores/nwc_store.rs", "NWC_STATUS", "crates/core/src/stores/nwc_store.rs"),
    ("crates/core/src/stores/wallet_balance_cache.rs", "CACHED_WALLET_BALANCES", "crates/core/src/stores/wallet_balance_cache.rs"),
    ("crates/core/src/stores/clink_store.rs", "CLINK_DEBITS", "crates/core/src/stores/clink_store.rs"),
    ("crates/core/src/stores/clink_store.rs", "NIP05_CLINK_OFFER_CACHE", "crates/core/src/stores/clink_store.rs"),
    ("crates/core/src/stores/profiles.rs", "PROFILE_REGISTRY", "crates/core/src/stores/profiles.rs"),
    ("crates/faith/src/stores/quran_store.rs", "ALL_EDITIONS", "crates/faith/src/stores/quran_store.rs"),
    ("crates/faith/src/stores/quran_store.rs", "AUDIO_EDITIONS", "crates/faith/src/stores/quran_store.rs"),
    ("crates/faith/src/stores/quran_store.rs", "CURRENT_SURAH_HIGHLIGHTS", "crates/faith/src/stores/quran_store.rs"),
    ("crates/faith/src/stores/quran_store.rs", "CURRENT_TRANSLATION", "crates/faith/src/stores/quran_store.rs"),
    ("crates/faith/src/stores/quran_store.rs", "DOWNLOADED_EDITIONS", "crates/faith/src/stores/quran_store.rs"),
    ("crates/faith/src/stores/quran_store.rs", "DOWNLOAD_IN_PROGRESS", "crates/faith/src/stores/quran_store.rs"),
    ("crates/faith/src/stores/quran_store.rs", "FAVORITE_EDITIONS", "crates/faith/src/stores/quran_store.rs"),
    ("crates/faith/src/stores/quran_store.rs", "GROUPED_EDITIONS", "crates/faith/src/stores/quran_store.rs"),
    ("crates/faith/src/stores/quran_store.rs", "LAST_POSITION", "crates/faith/src/stores/quran_store.rs"),
    ("crates/faith/src/stores/quran_store.rs", "RECENT_POSITIONS", "crates/faith/src/stores/quran_store.rs"),
    ("crates/faith/src/stores/quran_store.rs", "LATEST_REQUESTED_HIGHLIGHT_SURAH", "crates/faith/src/stores/quran_store.rs"),
    ("crates/faith/src/stores/quran_store.rs", "LOADING_EDITIONS", "crates/faith/src/stores/quran_store.rs"),
    ("crates/faith/src/stores/quran_store.rs", "QURAN_STORE_INITIALIZED", "crates/faith/src/stores/quran_store.rs"),
    ("crates/faith/src/stores/quran_store.rs", "SURAH_LIST", "crates/faith/src/stores/quran_store.rs"),
    ("crates/faith/src/stores/quran_store.rs", "TRANSLATION_EDITIONS", "crates/faith/src/stores/quran_store.rs"),
    ("crates/faith/src/stores/quran_store.rs", "USER_HIGHLIGHTS", "crates/faith/src/stores/quran_store.rs"),
    ("crates/core/src/stores/relay/coverage.rs", "FOLLOW_OUTBOX_PLAN", "crates/core/src/stores/relay/coverage.rs"),
    ("crates/core/src/stores/relay/coverage.rs", "RELAY_COVERAGE", "crates/core/src/stores/relay/coverage.rs"),
    ("crates/core/src/stores/onboarding_keys.rs", "APP_TERMS_ACCEPTED", "crates/core/src/stores/onboarding_keys.rs"),
    ("crates/core/src/stores/onboarding_keys.rs", "CONVERSION_STAGE", "crates/core/src/stores/onboarding_keys.rs"),
    ("crates/core/src/stores/onboarding_keys.rs", "FUNDS_KEY_MODAL_OPEN", "crates/core/src/stores/onboarding_keys.rs"),
    ("crates/core/src/stores/onboarding_keys.rs", "FUNDS_KEY_READY", "crates/core/src/stores/onboarding_keys.rs"),
    ("crates/core/src/stores/onboarding_keys.rs", "FUNDS_SCHEMA_VERSION", "crates/core/src/stores/onboarding_keys.rs"),
    ("crates/core/src/stores/onboarding_keys.rs", "UNSWEPT_LEGACY_SECRETS", "crates/core/src/stores/onboarding_keys.rs"),
    ("crates/core/src/stores/onboarding_keys.rs", "UPGRADE_BANNER_DISMISSED", "crates/core/src/stores/onboarding_keys.rs"),
    ("crates/core/src/stores/relay/nip65/mod.rs", "BLOCKED_RELAYS", "stores/account_reset.rs"),
    ("crates/core/src/stores/relay/nip65/mod.rs", "BROADCAST_RELAYS", "stores/account_reset.rs"),
    ("crates/core/src/stores/relay/nip65/mod.rs", "FAVORITE_RELAYS", "stores/account_reset.rs"),
    ("crates/core/src/stores/relay/nip65/mod.rs", "INDEXER_RELAYS", "stores/account_reset.rs"),
    ("crates/core/src/stores/relay/nip65/mod.rs", "OUTBOX_RELAYS", "stores/account_reset.rs"),
    ("crates/core/src/stores/relay/nip65/mod.rs", "PROXY_RELAYS", "stores/account_reset.rs"),
    ("crates/core/src/stores/relay/nip65/apply.rs", "RELAY_LIST_SUBSCRIPTION_ID", "crates/core/src/stores/relay/nip65/apply.rs"),
    ("crates/core/src/stores/relay/nip65/mod.rs", "SEARCH_RELAYS", "stores/account_reset.rs"),
    ("crates/core/src/stores/relay/nip65/mod.rs", "TRUSTED_RELAYS", "stores/account_reset.rs"),
    ("crates/core/src/stores/relay/nip65/mod.rs", "USER_RELAY_METADATA", "stores/account_reset.rs"),
    ("crates/core/src/stores/relay/signals.rs", "USER_RELAYS_APPLIED", "crates/core/src/stores/nostr_client/mod.rs"),
    ("crates/wallets-ui/src/stores/bch/signals.rs", "BCH_ADDRESS_CACHE", "crates/wallets-ui/src/stores/bch/signals.rs"),
    ("crates/wallets-ui/src/stores/bch/signals.rs", "BCH_WALLET", "crates/wallets-ui/src/stores/bch/signals.rs"),
    ("crates/wallets-ui/src/stores/btc/signals.rs", "BTC_ONCHAIN_WALLET", "crates/wallets-ui/src/stores/btc/signals.rs"),
    ("crates/wallets-ui/src/stores/bch/verifier.rs", "VERIFIED_BCH_TIPS_VERSION", "crates/wallets-ui/src/stores/bch/verifier.rs"),
    ("crates/wallets-ui/src/stores/spark/signals.rs", "SPARK_WALLET", "crates/wallets-ui/src/stores/spark/signals.rs"),
    ("crates/wallets-ui/src/stores/scruple/signals.rs", "SCRUPLE_TIP_CONFIG_CACHE", "crates/wallets-ui/src/stores/scruple/signals.rs"),
    ("crates/wallets-ui/src/stores/scruple/signals.rs", "SCRUPLE_WALLET", "crates/wallets-ui/src/stores/scruple/signals.rs"),
    ("crates/wallets-ui/src/stores/scruple/verifier.rs", "VERIFIED_TIP_COMMITMENTS_VERSION", "crates/wallets-ui/src/stores/scruple/verifier.rs"),
    ("crates/shop/src/stores/shop_store/feeds.rs", "SHOP_RELAY_FRESHNESS", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "ALL_COLLECTIONS", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "BUYER_ORDERS", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "CART_DRAWER_OPEN", "stores/account_reset.rs"),
    ("crates/core/src/lifecycle.rs", "LIVE_MINI_PLAYER_ACTIVE", "stores/account_reset.rs"),
    ("crates/core/src/lifecycle.rs", "AUDIO_PLAYER_CHROME", "stores/account_reset.rs"),
    ("crates/core/src/lifecycle.rs", "PLAYBACK_SNAPSHOT", "stores/account_reset.rs"),
    ("crates/audio/src/stores/audio/music_player/mod.rs", "MUSIC_PLAYER", "crates/audio/src/stores/audio/music_player/mod.rs"),
    ("crates/video-live/src/stores/live_store.rs", "LIVE_MINI_PLAYER", "crates/video-live/src/stores/live_store.rs"),
    ("crates/core/src/lifecycle.rs", "MOSTRO_ACTIVATED", "stores/account_reset.rs"),
    ("crates/core/src/lifecycle.rs", "MOSTRO_UNREAD_TOTAL", "stores/account_reset.rs"),
    ("crates/core/src/lifecycle.rs", "MOSTRO_HAS_BLOCKERS", "stores/account_reset.rs"),
    ("crates/core/src/lifecycle.rs", "NEST_ROOM_ACTIVE", "stores/account_reset.rs"),
    ("crates/core/src/lifecycle.rs", "CALL_OVERLAY_ACTIVE", "crates/core/src/stores/call_store.rs"),
    ("crates/core/src/stores/call_store.rs", "ACTIVE_CALL", "crates/core/src/stores/call_store.rs"),
    ("crates/core/src/stores/call_store.rs", "CALL_WATCHER_INIT_SECS", "crates/core/src/stores/call_store.rs"),
    ("crates/core/src/stores/bolt12_store.rs", "BOLT12_OFFERS_CACHE", "crates/core/src/stores/bolt12_store.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "CART_ITEMS", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "CART_TOTAL_BCH_SATS", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "CART_TOTAL_GRAINS", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "CART_TOTAL_SATS", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "COMMERCE_RELAY_FANOUT", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "EVENT_MARKETS", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "EVENT_MARKETS_STORE", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "MY_COLLECTIONS", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "MY_PRODUCTS", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "MY_SHIPPING_OPTIONS", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "PRODUCTS_STORE", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "PRODUCT_REVIEWS_STORE", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "SELLER_ORDERS", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "SHIPPING_STORE", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "SHOP_DB", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/mod.rs", "SHOP_INITIALIZED", "crates/shop/src/stores/shop_store/mod.rs"),
    ("crates/shop/src/stores/shop_store/presets.rs", "SHOPPER_PRESETS", "crates/shop/src/stores/shop_store/presets.rs"),
    ("crates/core/src/stores/signer.rs", "CURRENT_SIGNER", "crates/core/src/stores/signer.rs"),
    ("crates/core/src/stores/signer.rs", "SIGNER_INFO", "crates/core/src/stores/signer.rs"),
    ("stores/social/attestation_store.rs", "ATTESTATIONS_BY_TARGET", "stores/social/attestation_store.rs"),
    ("stores/fitness_store.rs", "FITNESS_GOALS", "stores/fitness_store.rs"),
    ("stores/fitness_store.rs", "PERSONAL_WORKOUTS", "stores/fitness_store.rs"),
    ("stores/fitness_store.rs", "PERSONAL_WORKOUTS_LOADED", "stores/fitness_store.rs"),
    ("crates/social-spaces/src/stores/channel_store.rs", "HIDDEN_CHANNEL_MESSAGES", "crates/social-spaces/src/stores/channel_store.rs"),
    ("crates/social-spaces/src/stores/channel_store.rs", "MUTED_CHANNEL_USERS", "crates/social-spaces/src/stores/channel_store.rs"),
    ("crates/social-spaces/src/stores/channel_store.rs", "USER_PUBLIC_CHATS", "crates/social-spaces/src/stores/channel_store.rs"),
    ("crates/social-spaces/src/stores/channel_store.rs", "USER_PUBLIC_CHATS_LOADED", "crates/social-spaces/src/stores/channel_store.rs"),
    ("crates/social-spaces/src/stores/community_store/mod.rs", "USER_PENDING_REQUESTS", "crates/social-spaces/src/stores/community_store/mod.rs"),
    ("stores/social/dms/groups.rs", "DM_DRAFTS", "stores/social/dms/groups.rs"),
    ("stores/social/dms/groups.rs", "DM_LAST_READ", "stores/social/dms/groups.rs"),
    ("stores/social/dms/groups.rs", "DM_PREFS", "stores/social/dms/groups.rs"),
    ("stores/social/dms/groups.rs", "DM_UI_STATE_REVISION", "stores/social/dms/groups.rs"),
    ("stores/social/dms/groups.rs", "DM_DELIVERY_STATUS", "stores/social/dms/groups.rs"),
    ("stores/social/dms/groups.rs", "ACTIVE_DM_CONVERSATION", "stores/social/dms/groups.rs"),
    ("stores/social/dms/mod.rs", "CONVERSATIONS", "stores/social/dms/groups.rs"),
    ("stores/social/dms/mod.rs", "CONVERSATIONS_REVISION", "stores/social/dms/groups.rs"),
    ("stores/social/dms/mod.rs", "DECRYPTED_BY_PARTNER", "stores/social/dms/groups.rs"),
    ("stores/social/dms/mod.rs", "LAST_DM_SYNC", "stores/social/dms/groups.rs"),
    ("stores/social/dms/sync.rs", "DM_HAS_MORE_HISTORY", "stores/social/dms/groups.rs"),
    ("stores/social/dms/sync.rs", "DM_OLDEST_WRAP_TS", "stores/social/dms/groups.rs"),
    ("stores/social/dms/sync.rs", "DM_RELAY_HISTORY", "stores/social/dms/groups.rs"),
    ("crates/social-spaces/src/stores/group_store/mod.rs", "GROUP_INITIALIZED", "crates/social-spaces/src/stores/group_store/mod.rs"),
    ("crates/social-spaces/src/stores/group_store/mod.rs", "GROUP_PINNED_CACHE", "crates/social-spaces/src/stores/group_store/mod.rs"),
    ("crates/social-spaces/src/stores/group_store/mod.rs", "GROUP_VIEW_MODE", "crates/social-spaces/src/stores/group_store/mod.rs"),
    ("crates/social-spaces/src/stores/group_store/mod.rs", "MUTED_GROUPS", "crates/social-spaces/src/stores/group_store/mod.rs"),
    ("crates/social-spaces/src/stores/group_store/mod.rs", "USER_GROUP_RELAYS", "crates/social-spaces/src/stores/group_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "ACTIVE_MLS_GROUP", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_DEVICE_SYNC_PROGRESS", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_GROUP_ALERTS", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_GROUP_HAS_OLDER", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_GROUPS", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_HISTORY_NOTICES", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_IMPORT_STATE", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_KEY_PACKAGE_REF", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_MESSAGES", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_MESSAGES_REVISION", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_OPTED_IN", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_PAIRING_STATUS", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_PEER_PQ_ALERTS", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_PENDING_SENDS", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_PENDING_WELCOMES", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_PUSH_GOSSIP_STATUS", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_READINESS_STATE", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_REJOIN_STATUS", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "MARMOT_SIGN_IN_ALERTS", "stores/social/marmot_store/mod.rs"),
    ("crates/core/src/lifecycle.rs", "UNIFIED_CHAT_INDEX", "stores/social/unified_messages.rs"),
    ("crates/core/src/lifecycle.rs", "UNIFIED_CHAT_ROWS", "stores/social/unified_messages.rs"),
    ("stores/social/spaces_inbox_bridge.rs", "SPACES_INBOX_CHANNELS", "stores/social/spaces_inbox_bridge.rs"),
    ("stores/social/spaces_inbox_bridge.rs", "SPACES_INBOX_GROUPS", "stores/social/spaces_inbox_bridge.rs"),
    ("stores/social/spaces_inbox_bridge.rs", "SPACES_INBOX_LOADING", "stores/social/spaces_inbox_bridge.rs"),
    ("stores/social/spaces_inbox_bridge.rs", "SPACES_INBOX_REVISION", "stores/social/spaces_inbox_bridge.rs"),
    ("stores/social/nest_room_store.rs", "NEST_ROOM", "stores/social/nest_room_store.rs"),
    ("stores/social/ots_store.rs", "OTS_VERDICT_STORE", "stores/account_reset.rs"),
    ("crates/mostro-ui/src/stores/p2p_store.rs", "P2P_ORDERS_CACHE", "crates/mostro-ui/src/stores/p2p_store.rs"),
    ("crates/mostro-ui/src/stores/p2p_store.rs", "P2P_ORDERS_VERSION", "crates/mostro-ui/src/stores/p2p_store.rs"),
    ("crates/core/src/stores/social/agent_attestation_store.rs", "HELD_AGENT_ATTESTATION", "crates/core/src/stores/social/agent_attestation_store.rs"),
    ("crates/core/src/stores/social/lists_store.rs", "LISTS_VERSION", "crates/core/src/stores/social/lists_store.rs"),
    ("crates/core/src/stores/social/lists_store.rs", "MUTE_SET_INDEX_VERSION", "crates/core/src/stores/social/lists_store.rs"),
    ("crates/core/src/stores/social/lists_store.rs", "SUBSCRIBED_MUTE_SETS", "crates/core/src/stores/social/lists_store.rs"),
    ("crates/core/src/stores/social/lists_store.rs", "SUBSCRIBED_MUTE_SET_COORDS", "crates/core/src/stores/social/lists_store.rs"),
    ("crates/core/src/stores/social/lists_store.rs", "USER_LISTS_STORE", "crates/core/src/stores/social/lists_store.rs"),
    ("crates/core/src/stores/social/user_status_store.rs", "USER_GENERAL_STATUSES", "crates/core/src/stores/social/user_status_store.rs"),
    ("crates/core/src/stores/pow_queue.rs", "POW_QUEUE_JOBS", "crates/core/src/stores/pow_queue.rs"),
    ("crates/core/src/stores/privacy_lock.rs", "PRIVACY_LOCK_STATE", "crates/core/src/stores/privacy_lock.rs"),
    ("services/push_notifications.rs", "PUSH_RUNTIME_STATUS", "stores/account_reset.rs"),
    ("stores/social/ratings_store.rs", "RATINGS_BY_TARGET", "stores/social/ratings_store.rs"),
    ("crates/events-places/src/stores/trip_companion_store.rs", "TRAVEL_PASSPORT", "crates/events-places/src/stores/trip_companion_store.rs"),
    ("crates/events-places/src/stores/trip_companion_store.rs", "TRAVEL_PASSPORT_HYDRATED", "crates/events-places/src/stores/trip_companion_store.rs"),
    ("crates/events-places/src/stores/trip_companion_store.rs", "TRIP_SCRATCHPAD_HYDRATED", "crates/events-places/src/stores/trip_companion_store.rs"),
    ("crates/events-places/src/stores/trip_companion_store.rs", "TRIP_SCRATCHPADS", "crates/events-places/src/stores/trip_companion_store.rs"),
    ("stores/social/pin_boards_store/mod.rs", "USER_PINS_BY_TARGET", "stores/social/pin_boards_store/mod.rs"),
    ("stores/social/pin_boards_store/mod.rs", "USER_PINS_HYDRATED", "stores/social/pin_boards_store/mod.rs"),
    ("crates/social-spaces/src/stores/pinned_communities.rs", "PINNED_COMMUNITIES", "crates/social-spaces/src/stores/pinned_communities.rs"),
    ("crates/core/src/stores/social/pinned_notes.rs", "PINNED_EVENTS", "crates/core/src/stores/social/pinned_notes.rs"),
    ("crates/core/src/stores/subscription_coordinator.rs", "POLL_VOTES_LOADED", "crates/core/src/stores/subscription_coordinator.rs"),
    ("crates/core/src/stores/subscription_coordinator.rs", "POLL_VOTES_REGISTRY", "crates/core/src/stores/subscription_coordinator.rs"),
    ("crates/core/src/stores/social/pinned_notes.rs", "PINNED_REGISTRY", "crates/core/src/stores/social/pinned_notes.rs"),
    ("crates/core/src/stores/social/reactions_store.rs", "PREFERRED_REACTIONS", "stores/account_reset.rs"),
    ("crates/core/src/stores/social/reactions_store.rs", "REACTIONS_STATE", "stores/account_reset.rs"),
    ("crates/social-spaces/src/stores/topic_store/mod.rs", "SUBSCRIBED_TOPICS", "crates/social-spaces/src/stores/topic_store/mod.rs"),
    ("crates/core/src/stores/social/wot_store.rs", "WOT_EVENT_REPORTS", "crates/core/src/stores/social/wot_store.rs"),
    ("crates/core/src/stores/social/wot_store.rs", "WOT_PUBKEY_REPORTS", "crates/core/src/stores/social/wot_store.rs"),
    ("crates/core/src/stores/social/wot_store.rs", "WOT_TRUST_REGISTRY", "crates/core/src/stores/social/wot_store.rs"),
    ("crates/core/src/stores/social/wot_store.rs", "WOT_VERSION", "crates/core/src/stores/social/wot_store.rs"),
    ("crates/video-live/src/stores/live_store.rs", "FOLLOWING_LIVE_LOADED", "crates/video-live/src/stores/live_store.rs"),
    ("crates/video-live/src/stores/live_store.rs", "FOLLOWING_LIVE_NESTS", "crates/video-live/src/stores/live_store.rs"),
    ("crates/video-live/src/stores/live_store.rs", "FOLLOWING_LIVE_NESTS_LOADED", "crates/video-live/src/stores/live_store.rs"),
    ("crates/video-live/src/stores/live_store.rs", "FOLLOWING_LIVE_STREAMS", "crates/video-live/src/stores/live_store.rs"),
    ("crates/video-live/src/stores/video_store.rs", "BROKEN_VIDEO_REGISTRY", "crates/video-live/src/stores/video_store.rs"),
    ("crates/video-live/src/stores/video_store.rs", "VERTS_EDIT_DRAFT_HANDOFF", "crates/video-live/src/stores/video_store.rs"),
    ("crates/video-live/src/stores/video_store.rs", "VERTS_PLAYLIST_HANDOFF", "crates/video-live/src/stores/video_store.rs"),
    ("crates/video-live/src/stores/video_store.rs", "VIDEO_OPEN_FEED_WOT_ONLY", "crates/video-live/src/stores/video_store.rs"),
    ("crates/video-live/src/stores/verts_prefetch.rs", "VERTS_SLOT_OVERRIDE_URLS", "crates/video-live/src/stores/verts_prefetch.rs"),
    ("stores/stories_store/mod.rs", "STORIES", "stores/stories_store/mod.rs"),
    ("stores/stories_store/mod.rs", "STORIES_LOADED", "stores/stories_store/mod.rs"),
    ("stores/stories_store/receipts.rs", "DROPPED_BATCHES", "stores/stories_store/receipts.rs"),
    ("stores/stories_store/receipts.rs", "OWNER", "stores/stories_store/receipts.rs"),
    ("stores/stories_store/receipts.rs", "PENDING", "stores/stories_store/receipts.rs"),
    ("stores/stories_store/receipts.rs", "SENT", "stores/stories_store/receipts.rs"),
    ("stores/stories_store/receipts.rs", "STORY_VIEWS", "stores/stories_store/receipts.rs"),
    ("stores/stories_store/receipts.rs", "STORY_VIEWS_REVISION", "stores/stories_store/receipts.rs"),
    ("stores/stories_store/seen.rs", "SEEN_STORIES", "stores/stories_store/seen.rs"),
    ("crates/core/src/lifecycle.rs", "ACTIVE_QUICK_AI_CONTEXT", "stores/account_reset.rs"),
    ("crates/ai-chat/src/stores/ai_chat_seed_store.rs", "PENDING_AI_CHAT_PROMOTION", "routes/ai_chat_split.rs"),
    ("crates/core/src/stores/ui/mod.rs", "PENDING_CREATE_MODAL", "stores/account_reset.rs"),
    ("crates/core/src/stores/ui/incoming_share.rs", "PENDING_INCOMING_SHARE", "stores/account_reset.rs"),
    ("crates/core/src/stores/ui/incoming_share.rs", "PENDING_SHARE_SEED", "stores/account_reset.rs"),
    ("stores/ui/back_navigation.rs", "ACCOUNT_SWITCHER_OPEN", "stores/account_reset.rs"),
    ("crates/ai-chat/src/stores/ai_provider_store.rs", "AI_PROVIDER_STATE", "crates/ai-chat/src/stores/ai_provider_store.rs"),
    ("crates/ai-chat/src/stores/ai_provider_store.rs", "PROVIDER_STATE_SAVE_EVENT", "crates/ai-chat/src/stores/ai_provider_store.rs"),
    ("crates/core/src/stores/ui/emoji_store.rs", "CUSTOM_EMOJIS", "crates/core/src/stores/ui/emoji_store.rs"),
    ("crates/core/src/stores/ui/emoji_store.rs", "EMOJI_PACK_REFS", "crates/core/src/stores/ui/emoji_store.rs"),
    ("stores/ui/create_menu_store.rs", "CREATE_MENU_PREFS", "stores/account_reset.rs"),
    ("crates/core/src/stores/ui/emoji_store.rs", "EMOJI_SETS", "crates/core/src/stores/ui/emoji_store.rs"),
    ("crates/core/src/stores/ui/emoji_store.rs", "RECENT_EMOJIS", "crates/core/src/stores/ui/emoji_store.rs"),
    ("stores/chess/lobby_state.rs", "CHESS_LOBBY", "stores/account_reset.rs"),
    ("stores/media/gif_store.rs", "CURRENT_SEARCH_QUERY", "stores/media/gif_store.rs"),
    ("stores/media/gif_store.rs", "GIF_LOADING", "stores/media/gif_store.rs"),
    ("stores/media/gif_store.rs", "GIF_OLDEST_TIMESTAMP", "stores/media/gif_store.rs"),
    ("stores/media/gif_store.rs", "GIF_RESULTS", "stores/media/gif_store.rs"),
    ("stores/media/gif_store.rs", "GIF_SEARCH_SEQ", "stores/media/gif_store.rs"),
    ("stores/media/gif_store.rs", "RECENT_GIFS", "stores/media/gif_store.rs"),
    ("crates/events-places/src/stores/deflock_store.rs", "FILTERS", "crates/events-places/src/stores/deflock_store.rs"),
    ("crates/events-places/src/stores/deflock_store.rs", "VIEWPORT", "crates/events-places/src/stores/deflock_store.rs"),
    ("crates/events-places/src/stores/places_store.rs", "VIEWPORT", "crates/events-places/src/stores/places_store.rs"),
    ("stores/ui/notifications.rs", "ETAG_QTAG_SUBS", "stores/ui/notifications.rs"),
    ("stores/ui/notifications.rs", "LAST_PUBLISHED_AT", "stores/account_reset.rs"),
    ("stores/ui/notifications.rs", "NOTIFICATIONS_CHECKED_AT", "stores/account_reset.rs"),
    ("stores/ui/notifications.rs", "OBSERVE_BADGE_GUARD", "stores/ui/notifications.rs"),
    ("stores/ui/notifications.rs", "PREVIOUS_CHECKED_AT", "stores/account_reset.rs"),
    ("stores/ui/notifications.rs", "REALTIME_SUB", "stores/ui/notifications.rs"),
    ("stores/ui/notifications.rs", "SUBSCRIPTION_ID", "stores/ui/notifications.rs"),
    ("stores/ui/notifications.rs", "UNREAD_COUNT", "stores/account_reset.rs"),
    ("crates/mostro-ui/src/stores/p2p_settings.rs", "MOSTRO_SETTINGS", "routes/mostro_split.rs"),
    ("crates/mostro-ui/src/stores/p2p_settings.rs", "MOSTRO_SETTINGS_STATE", "routes/mostro_split.rs"),
    ("crates/core/src/stores/media/lightbox_store.rs", "LIGHTBOX_STATE", "crates/core/src/stores/media/lightbox_store.rs"),
    ("crates/core/src/stores/ui/settings_store.rs", "PUBLISH_CLIENT_TAG_SAVE_PENDING", "stores/account_reset.rs"),
    ("crates/core/src/stores/ui/settings_store.rs", "SETTINGS", "crates/core/src/stores/ui/settings_store.rs"),
    ("crates/core/src/stores/ui/settings_store.rs", "SETTINGS_ERROR", "stores/account_reset.rs"),
    ("crates/core/src/stores/ui/settings_store.rs", "SETTINGS_LOADING", "stores/account_reset.rs"),
    ("crates/core/src/stores/ui/settings_store.rs", "SETTINGS_STATE", "stores/account_reset.rs"),
    ("stores/ui/sidebar_store.rs", "FAST_PASS_PREFS", "stores/account_reset.rs"),
    ("stores/ui/sidebar_store.rs", "SIDEBAR_ITEMS", "stores/account_reset.rs"),
    ("stores/ui/sidebar_store.rs", "SIDEBAR_SLOT_COUNT", "stores/account_reset.rs"),
    ("stores/ui/sidebar_store.rs", "SIDEBAR_STATE", "stores/account_reset.rs"),
    ("crates/core/src/stores/ui/sync_store.rs", "SYNC_SERVICE_STATE", "stores/account_reset.rs"),
    ("stores/user_prefs/mod.rs", "LAST_PUBLISHED_EVENT_ID", "stores/account_reset.rs"),
    ("stores/user_prefs/mod.rs", "LAST_PUBLISHED_MOSTRO_EVENT_ID", "stores/account_reset.rs"),
    ("stores/user_prefs/mod.rs", "MAIN_SUBSCRIPTION", "stores/user_prefs/sidecar.rs"),
    ("stores/user_prefs/mod.rs", "MOSTRO_PREFS_CREATED_AT", "stores/account_reset.rs"),
    ("stores/user_prefs/mod.rs", "MOSTRO_PREFS_EVENT_ID", "stores/account_reset.rs"),
    ("stores/user_prefs/mod.rs", "MOSTRO_PREFS_LOAD_STATE", "stores/account_reset.rs"),
    ("stores/user_prefs/mod.rs", "MOSTRO_SUBSCRIPTION", "stores/user_prefs/sidecar.rs"),
    ("crates/core/src/prefs_types.rs", "USER_PREFS_CREATED_AT", "stores/account_reset.rs"),
    ("stores/user_prefs/mod.rs", "USER_PREFS_EVENT_ID", "stores/account_reset.rs"),
    ("crates/core/src/prefs_types.rs", "USER_PREFS_STATE", "stores/account_reset.rs"),
    ("stores/webbookmarks.rs", "WEB_BOOKMARKS", "stores/webbookmarks.rs"),
    ("crates/weather/src/stores/location_store.rs", "LOCATIONS", "crates/weather/src/stores/mod.rs"),
    ("crates/weather/src/stores/location_store.rs", "SELECTED_LOCATION_INDEX", "crates/weather/src/stores/mod.rs"),
    ("crates/weather/src/stores/weather_settings.rs", "WEATHER_SETTINGS", "crates/weather/src/stores/mod.rs"),
    ("crates/weather/src/stores/weather_store.rs", "WEATHER_DATA", "crates/weather/src/stores/mod.rs"),
    ("crates/weather/src/stores/weather_store.rs", "WEATHER_ERROR", "crates/weather/src/stores/mod.rs"),
    ("crates/weather/src/stores/weather_store.rs", "WEATHER_LOADING", "crates/weather/src/stores/mod.rs"),
];

/// Statics the logout path does not clear: the declaring file and the
/// signal. See the module text above for what that does and does not mean.
#[cfg(test)]
const NOT_CLEARED_AT_LOGOUT: &[(&str, &str)] = &[
    ("crates/core/src/lifecycle.rs", "ACTIVE_MARMOT_WORKSPACE"),
    ("crates/core/src/lifecycle.rs", "FUNDS_KEY_GENERATION"),
    ("crates/core/src/lifecycle.rs", "OPTIMISTIC_FEED_REV"),
    ("crates/shared-ui/src/components/media/lightbox.rs", "VIEWPORT_KNOWN"),
    ("crates/shared-ui/src/components/media/lightbox.rs", "VIEWPORT_SIZE"),
    ("components/web_vault_modal.rs", "WEB_VAULT_LOCKED"),
    ("components/web_vault_modal.rs", "WEB_VAULT_PASSPHRASE_ENABLED"),
    ("crates/core/src/stores/privacy_lock.rs", "PRIVACY_LOCK_CONFIG"),
    ("crates/core/src/hooks/use_global_interaction.rs", "INTERACTION_QUEUE"),
    ("crates/core/src/services/nip05.rs", "NIP05_CACHE"),
    ("crates/core/src/services/payments/btc_price.rs", "BCH_PRICES"),
    ("crates/core/src/services/payments/btc_price.rs", "BTC_PRICES"),
    ("crates/core/src/services/payments/btc_price.rs", "MOSTRO_RATES"),
    ("crates/core/src/services/payments/btc_price.rs", "MOSTRO_RATES_EVENT_CREATED_AT"),
    ("crates/core/src/services/payments/btc_price.rs", "MOSTRO_RATES_FETCHED_AT"),
    ("crates/core/src/services/payments/btc_price.rs", "PRICE_LAST_FETCH"),
    ("crates/core/src/services/payments/lnurl.rs", "LNURL_PUBKEY_VERSION"),
    ("crates/core/src/services/payments/yadio.rs", "YADIO_LAST_FETCH"),
    ("crates/core/src/services/payments/yadio.rs", "YADIO_RATES"),
    ("crates/video-live/src/stores/live_store.rs", "LIVE_NOW_BY_HOST"),
    ("crates/video-live/src/stores/live_store.rs", "STREAM_LIVENESS"),
    ("stores/audio/voice_messages_store.rs", "VOICE_PLAYBACK"),
    ("crates/faith/src/stores/faith_store.rs", "AVAILABLE_COMMENTARIES"),
    ("crates/faith/src/stores/faith_store.rs", "VOTD_CATEGORIES"),
    ("crates/faith/src/stores/faith_store.rs", "VOTD_DATASET"),
    ("crates/events-places/src/stores/deflock_store.rs", "CAMERAS"),
    ("crates/events-places/src/stores/deflock_store.rs", "CAMERAS_LOADING"),
    ("crates/events-places/src/stores/deflock_store.rs", "FETCHED_BBOXES"),
    ("crates/events-places/src/stores/deflock_store.rs", "LAST_ERROR"),
    ("crates/events-places/src/stores/downloads/maps.rs", "MAP_DOWNLOAD_PROGRESS"),
    ("crates/events-places/src/stores/downloads/maps.rs", "MAP_PACKS"),
    ("crates/audio/src/stores/downloads/store.rs", "DOWNLOADS"),
    ("stores/dvm_store.rs", "DVM_PROVIDERS"),
    ("stores/dvm_store.rs", "DVM_PROVIDERS_LOADING"),
    ("crates/core/src/stores/edit_cache.rs", "EDIT_VERSION"),
    ("crates/core/src/stores/media/active_media.rs", "ACTIVE_MEDIA"),
    ("crates/core/src/stores/media/active_media.rs", "MEDIA_ASPECT_CACHE"),
    ("crates/core/src/stores/media/blossom_store/local_cache.rs", "LOCAL_CACHE_STATUS"),
    ("crates/core/src/stores/media/blossom_store/transfer.rs", "UPLOAD_PROGRESS"),
    ("crates/core/src/stores/media/blossom_store/transfer.rs", "UPLOAD_PROGRESS_GEN"),
    ("crates/core/src/stores/media/nip96_store.rs", "CURRENT_UPLOAD_ID"),
    ("crates/core/src/stores/media/nip96_store.rs", "NIP96_UPLOAD_PROGRESS"),
    ("crates/core/src/stores/memory_trim.rs", "MEMORY_TRIM_GENERATION"),
    ("crates/mostro-ui/src/stores/mostro/deeplink.rs", "PENDING_DEEP_LINK"),
    ("crates/core/src/stores/ndb/mod.rs", "NDB_LIVE_EVENTS"),
    ("stores/nsite/manifests.rs", "DISCOVERED_SITES"),
    ("stores/nsite/manifests.rs", "SITES_LOADING"),
    ("stores/games/catalog.rs", "GAME_LISTINGS"),
    ("stores/games/catalog.rs", "GAMES_ORDER"),
    ("stores/games/catalog.rs", "GAMES_LOADING"),
    ("stores/games/catalog.rs", "ENDORSEMENTS_BY_GAME"),
    ("stores/games/leaderboards.rs", "GAME_SCORES"),
    ("stores/games/leaderboards.rs", "RECENT_HIGH_SCORES"),
    ("stores/games/live_feed.rs", "GAMING_LIVE_STREAMS"),
    ("crates/core/src/stores/nostr_client/signals.rs", "CLIENT_INITIALIZED"),
    ("crates/core/src/stores/nostr_client/signals.rs", "CONTACTS_VERSION"),
    ("crates/core/src/stores/nwc_store.rs", "NWC_CONNECTION_GEN"),
    ("crates/core/src/stores/payto_targets_cache.rs", "PAYTO_TARGETS_VERSION"),
    ("crates/events-places/src/stores/places_store.rs", "BTCMAP_CATALOG"),
    ("crates/events-places/src/stores/places_store.rs", "BTCMAP_CATALOG_KEY"),
    ("crates/events-places/src/stores/places_store.rs", "BTCMAP_LAST_SYNC_SECS"),
    ("crates/events-places/src/stores/places_store.rs", "PLACES"),
    ("crates/core/src/stores/profiles.rs", "PROFILE_CACHE_VERSION"),
    ("crates/core/src/stores/profiles.rs", "PROFILE_FETCH_ERRORED"),
    ("crates/core/src/stores/profiles.rs", "PROFILE_QUEUE_VERSION"),
    ("crates/core/src/stores/profiles.rs", "PROFILE_REQUEST_QUEUE"),
    ("crates/core/src/stores/profiles.rs", "RECENT_FEED_PUBKEYS"),
    ("crates/core/src/stores/publish_queue/mod.rs", "PUBLISH_NOTICES"),
    ("crates/core/src/stores/publish_queue/mod.rs", "PUBLISH_QUEUE"),
    ("crates/core/src/stores/relay/health.rs", "RELAY_HEALTH"),
    ("crates/core/src/stores/relay/nip11_info.rs", "NIP11_INFO"),
    ("crates/core/src/stores/relay/nip65/mod.rs", "LOCAL_RELAYS"),
    ("services/sync.rs", "USER_SYNC_DIRECTION"),
    ("crates/core/src/stores/relay/signals.rs", "RELAY_CONNECTED"),
    ("crates/core/src/stores/relay/signals.rs", "RELAY_POOL"),
    ("crates/core/src/stores/relay/suggestions.rs", "RELAY_SUGGESTIONS"),
    ("crates/social-spaces/src/stores/community_store/mod.rs", "APPROVED_MEMBERS_CACHE"),
    ("stores/fitness_store.rs", "PERSONAL_WORKOUTS_LOADING"),
    ("crates/social-spaces/src/stores/channel_store.rs", "CHANNELS_STORE"),
    ("crates/social-spaces/src/stores/channel_store.rs", "CHANNEL_METADATA_STORE"),
    ("crates/social-spaces/src/stores/community_store/mod.rs", "BANNED_MEMBERS_CACHE"),
    ("crates/social-spaces/src/stores/community_store/mod.rs", "COMMUNITY_REPORTS_CACHE"),
    ("crates/social-spaces/src/stores/community_store/mod.rs", "COMMUNITY_RULES_CACHE"),
    ("crates/social-spaces/src/stores/community_store/mod.rs", "DECLINED_MEMBERS_CACHE"),
    ("crates/social-spaces/src/stores/community_store/mod.rs", "PENDING_JOIN_REQUESTS_CACHE"),
    ("crates/social-spaces/src/stores/community_store/mod.rs", "PINNED_POSTS_CACHE"),
    ("crates/social-spaces/src/stores/group_store/mod.rs", "GROUPS_LOADING"),
    ("crates/social-spaces/src/stores/group_store/mod.rs", "GROUP_ADMINS_CACHE"),
    ("crates/social-spaces/src/stores/group_store/mod.rs", "GROUP_LIVE_PRESENCE"),
    ("crates/social-spaces/src/stores/group_store/mod.rs", "GROUP_ROLES_CACHE"),
    ("stores/social/nest_room_store.rs", "CLIFF_TASK"),
    ("stores/social/nest_room_store.rs", "HEARTBEAT_TASK"),
    ("stores/social/nest_room_store.rs", "JWT_REFRESH_TASK"),
    ("stores/social/nest_room_store.rs", "LEVEL_POLL_TASK"),
    ("crates/social-spaces/src/stores/topic_store/mod.rs", "DISCOVERED_TOPICS"),
    ("crates/social-spaces/src/stores/topic_store/mod.rs", "LOADING_SUBSCRIPTIONS"),
    ("crates/social-spaces/src/stores/topic_store/mod.rs", "TOPIC_METADATA_CACHE"),
    ("stores/stories_store/mod.rs", "STORIES_TICK"),
    ("crates/core/src/stores/subscription_coordinator.rs", "APP_IN_BACKGROUND"),
    ("stores/ui/back_navigation.rs", "ACTIVE_NOTE_BACK_CONTEXT"),
    ("stores/ui/back_navigation.rs", "ADD_ACCOUNT_MODAL_OPEN"),
    ("stores/ui/back_navigation.rs", "ADDRESS_CUSTOM_HEADER_ACTIVE"),
    ("stores/ui/back_navigation.rs", "ADDRESS_FULL_VIEWPORT_MODE"),
    ("stores/ui/back_navigation.rs", "ADDRESS_WIDE_MODE"),
    ("stores/ui/back_navigation.rs", "ALL_APPS_OPEN"),
    ("stores/ui/back_navigation.rs", "CLOSE_FRIENDS_MODAL_OPEN"),
    ("stores/ui/back_navigation.rs", "CREATE_LAUNCHER_ANCHOR"),
    ("stores/ui/back_navigation.rs", "CREATE_LAUNCHER_PHASE"),
    ("stores/ui/back_navigation.rs", "CREATE_MENU_CUSTOMIZER_OPEN"),
    ("stores/ui/back_navigation.rs", "HOME_SCROLL_TOP_NONCE"),
    ("stores/ui/back_navigation.rs", "MOBILE_SEARCH_OPEN"),
    ("stores/ui/back_navigation.rs", "MOBILE_SIDEBAR_OPEN"),
    ("stores/ui/back_navigation.rs", "MOBILE_SIDEBAR_PAGE"),
    ("stores/ui/back_navigation.rs", "PHOTO_COMMENTS_SHEET_OPEN"),
    ("stores/ui/back_navigation.rs", "PHOTOS_WIDE_MODE"),
    ("crates/core/src/stores/ui/mod.rs", "VERTS_OVERLAY_OPEN"),
    ("crates/core/src/stores/ui/mod.rs", "VIDEO_CUSTOM_HEADER_ACTIVE"),
    ("stores/ui/back_navigation.rs", "SIDEBAR_CUSTOMIZER_OPEN"),
    ("stores/ui/back_navigation.rs", "STORY_VIEWER_OPEN"),
    ("crates/core/src/stores/ui/emoji_store.rs", "DISCOVERABLE_EMOJI_PACKS"),
    ("crates/core/src/stores/ui/emoji_store.rs", "DISCOVERABLE_EMOJI_PACKS_FETCH_TIME"),
    ("crates/core/src/stores/ui/emoji_store.rs", "DISCOVERABLE_EMOJI_PACKS_LOADING"),
    ("crates/core/src/stores/ui/i18n.rs", "ACTIVE_LOCALE"),
    ("crates/core/src/stores/ui/i18n.rs", "LOCALE_OVERRIDE"),
    ("crates/core/src/stores/ui/i18n.rs", "LOCALE_CATALOG_VERSION"),
    ("crates/core/src/stores/ui/notices.rs", "USER_NOTICES"),
    ("crates/core/src/stores/ui/online_status.rs", "ONLINE_STATUS"),
    ("stores/ui/scroll_restore.rs", "HOME_SCROLL_ANCHOR"),
    ("stores/ui/scroll_restore.rs", "PENDING_SCROLL_TARGET"),
    ("stores/ui/scroll_restore.rs", "SCROLL_POSITIONS"),
    ("crates/core/src/stores/ui/theme_store.rs", "SYSTEM_THEME_IS_DARK"),
    ("crates/core/src/stores/ui/theme_store.rs", "THEME"),
    ("crates/core/src/prefs_types.rs", "AUTH_RESTORING"),
    ("stores/workout_template_cache.rs", "WORKOUT_TEMPLATE_CACHE_VERSION"),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `Signal::global` static is on exactly one of the two lists, the
    /// lists do not rot, and every "cleared" entry names a file that really
    /// writes its signal — so a new account-scoped signal cannot appear
    /// unrecorded, which is how the creation ledger's missing reset went
    /// unnoticed.
    #[test]
    fn every_global_signal_is_classified() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        collect_rust_files(&manifest.join("src"), &mut files);
        let mut sources: Vec<(String, String)> = files
            .iter()
            .map(|file| {
                let path = file
                    .strip_prefix(manifest.join("src"))
                    .expect("source under src/")
                    .to_string_lossy()
                    .replace('\\', "/");
                let text = std::fs::read_to_string(file).expect("read source");
                (path, without_test_items(&text))
            })
            .collect();
        let crates_dir = manifest.join("crates");
        if let Ok(entries) = std::fs::read_dir(&crates_dir) {
            let mut crate_dirs: Vec<std::path::PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            crate_dirs.sort();
            for crate_dir in crate_dirs {
                let member_src = crate_dir.join("src");
                if !member_src.is_dir() {
                    continue;
                }
                let mut member_files = Vec::new();
                collect_rust_files(&member_src, &mut member_files);
                for file in member_files {
                    let path = file
                        .strip_prefix(manifest)
                        .expect("source under workspace root")
                        .to_string_lossy()
                        .replace('\\', "/");
                    let text = std::fs::read_to_string(&file).expect("read source");
                    sources.push((path, without_test_items(&text)));
                }
            }
        }

        // The universe: every `static NAME: … Signal::global(…)`.
        let universe: std::collections::BTreeSet<(String, String)> = sources
            .iter()
            .flat_map(|(path, code)| {
                global_signal_statics(code).map(move |name| (path.clone(), name))
            })
            .collect();

        let cleared: std::collections::BTreeSet<(String, String)> = CLEARED_AT_LOGOUT
            .iter()
            .map(|(file, signal, _)| ((*file).to_string(), (*signal).to_string()))
            .collect();
        let not_cleared: std::collections::BTreeSet<(String, String)> =
            NOT_CLEARED_AT_LOGOUT
                .iter()
                .map(|(file, signal)| ((*file).to_string(), (*signal).to_string()))
                .collect();

        let both: Vec<_> = cleared.intersection(&not_cleared).collect();
        assert!(both.is_empty(), "on both lists: {both:?}");

        let classified: std::collections::BTreeSet<(String, String)> =
            cleared.union(&not_cleared).cloned().collect();
        let unclassified: Vec<_> = universe.difference(&classified).collect();
        assert!(
            unclassified.is_empty(),
            "a global signal that is on neither list — decide: clear it at logout (add it to the \
             registry above and to CLEARED_AT_LOGOUT) or record that it is not account-scoped \
             (NOT_CLEARED_AT_LOGOUT):\n{unclassified:?}"
        );
        let stale: Vec<_> = classified.difference(&universe).collect();
        assert!(
            stale.is_empty(),
            "an entry for a global signal that no longer exists — move or delete it:\n{stale:?}"
        );

        // Each "cleared" entry names a file whose logout-path code writes the
        // signal. (The registry's own test module seeds every signal it
        // lists, so test items are removed before looking.)
        let code_of = |file: &str| {
            sources
                .iter()
                .find(|(path, _)| path == file)
                .map(|(_, code)| code.as_str())
                .unwrap_or_else(|| panic!("`{file}` names no source file"))
        };
        for (file, signal, resetter) in CLEARED_AT_LOGOUT {
            assert!(
                writes_signal(code_of(resetter), code_of(file), signal),
                "`{resetter}` is named as clearing `{signal}` (declared in `{file}`) \
                 but never writes it"
            );
        }
    }

    /// The checker must know each way this crate writes a signal — and must
    /// not be satisfied by a read, by another signal's handle, or by a longer
    /// name. (Its handle rule once looked ahead from inside the name, saw
    /// the handle it was looking at as "the next one", and never matched.)
    #[test]
    fn writes_signal_knows_the_write_idioms() {
        let writes = |code: &str| writes_signal(code, "", "LIST");
        assert!(writes("*LIST.write() = None;"));
        assert!(writes("LIST.with_mut(|items| items.clear());"));
        assert!(writes("*LIST.peek().data().write() = Vec::new();"));
        assert!(writes("LIST.resolve().clear_entries();"));
        assert!(writes("*LIST.resolve().data().write() = Vec::new();"));
        assert!(writes(
            "let store = LIST.resolve();\nlet mut data = store.data();\ndata.write().clear();"
        ));
        assert!(writes(
            "let store = LIST.read();\nlet mut data = store.data();\ndata.write().clear();"
        ));
        assert!(writes("let mut slot = LIST.write();\nslot.drain(..);\n*slot = kept;"));
        assert!(!writes("let current = LIST.read().peek().clone();"));
        assert!(!writes("let current = LIST.resolve().peek_entry(\"k\");"));
        assert!(!writes(
            "let mine = LIST.read();\nlet theirs = OTHER.read();\nlet mut data = theirs.data();\ndata.write().clear();"
        ));
        assert!(!writes("*MY_LIST.write() = None;"));

        // Handed to another module as a `&'static` field, written there.
        let declared_in = "const SLOT: Slot = Slot { list: &LIST, other: &LIST_SUFFIX };";
        assert!(writes_signal("B::SLOT.list.write().take();", declared_in, "LIST"));
        assert!(!writes_signal("B::SLOT.list.read().is_some();", declared_in, "LIST"));
    }

    fn collect_rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                collect_rust_files(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }

    /// The names of the global reactive statics declared in `code`: every
    /// `static NAME: …` declaration (the keyword on its own — not the tail of
    /// a longer name, and not the `'static` lifetime) whose initializer up to
    /// its `;` is a `Signal::global(`, `GlobalSignal::new(`, or `Global::new(`.
    fn global_signal_statics(code: &str) -> impl Iterator<Item = String> + '_ {
        code.match_indices("static")
            .filter(|(at, _)| {
                code[..*at]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '\''))
            })
            .filter_map(move |(at, _)| {
                let rest = code[at + "static".len()..].trim_start();
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                // A declaration reads `static NAME:`; `'static str` does not.
                let after_name = rest[name.len()..].trim_start();
                if !after_name.starts_with(':') {
                    return None;
                }
                let end = rest.find(';')?;
                let decl = &rest[..end];
                let is_global_reactive = decl.contains("Signal::global(")
                    || decl.contains("GlobalSignal::new(")
                    || decl.contains("Global::new(");
                (name.len() > 2 && is_global_reactive).then_some(name)
            })
    }

    /// Whether `code` writes the signal/store `name`, which `declared_in` declares:
    ///
    /// * directly — `NAME.write()`, `NAME.set(..)`, `NAME.with_mut(..)`; or
    /// * through a `Store` / `EntityMap` handle taken from the signal/store
    ///   (`.read()`, `.peek()`, `.resolve()`) and written through `.data()…write()`,
    ///   `.clear_entries()`, `.remove_entry(`, or `.set(` — the look-ahead ends
    ///   where a handle is next taken from any other signal/store, or 240
    ///   characters on; or
    /// * through a `&'static` reference: `declared_in` hands the signal to
    ///   another module as a field (`subscription: &NAME`) and `code` writes
    ///   that field (`slot.subscription.write()`).
    fn writes_signal(code: &str, declared_in: &str, name: &str) -> bool {
        let direct = [".write()", ".set(", ".with_mut("]
            .iter()
            .any(|suffix| whole_occurrences(code, &format!("{name}{suffix}")).next().is_some());
        if direct {
            return true;
        }
        let through_handle = [".read()", ".peek()", ".resolve()"].iter().any(|handle| {
            whole_occurrences(code, &format!("{name}{handle}")).any(|at| {
                let rest = &code[at + name.len() + handle.len()..];
                let next_handle = [
                    rest.find(".read()"),
                    rest.find(".peek()"),
                    rest.find(".resolve()"),
                ]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or(rest.len());
                let window = &rest[..crate::utils::format::floor_char_boundary(rest, next_handle.min(240))];
                if window.contains(".clear_entries()") || window.contains(".remove_entry(") {
                    return true;
                }
                if *handle == ".resolve()" && (window.contains(".set(") || window.contains(".write()")) {
                    return true;
                }
                match window.find(".data()") {
                    Some(data) => window[data..].contains(".write()"),
                    None => false,
                }
            })
        });
        through_handle || fields_holding(declared_in, name).iter().any(|field| {
            [".write()", ".set(", ".with_mut("]
                .iter()
                .any(|suffix| code.contains(&format!(".{field}{suffix}")))
        })
    }

    /// The struct fields `declared_in` initialises with `&name`: the signal
    /// handed to another module, to be written through that field.
    fn fields_holding(declared_in: &str, name: &str) -> Vec<String> {
        let needle = format!(": &{name}");
        declared_in
            .match_indices(&needle)
            // `: &NAME`, not `: &NAME_SUFFIX`.
            .filter(|(at, _)| {
                declared_in[*at + needle.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
            })
            .filter_map(|(at, _)| {
                // The identifier that ends just before the `:`.
                let field = declared_in[..at]
                    .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .next()
                    .unwrap_or("");
                (!field.is_empty()).then(|| field.to_string())
            })
            .collect()
    }

    /// Offsets of `needle` in `code` where it is not the tail of a longer
    /// identifier (`FOO.write()` is not `MY_FOO.write()`).
    fn whole_occurrences<'a>(code: &'a str, needle: &'a str) -> impl Iterator<Item = usize> + 'a {
        code.match_indices(needle)
            .filter(|(at, _)| {
                code[..*at]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
            })
            .map(|(at, _)| at)
    }

    /// `text` without its `#[cfg(test)]` items, wherever they sit (this
    /// crate keeps test modules in the middle of files too). The attribute
    /// only counts at the start of a line, where an item's attribute is
    /// written; a mention of it inside a comment is text.
    fn without_test_items(text: &str) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some(at) = item_test_attribute(rest) {
            out.push_str(&rest[..at]);
            // The item the attribute is on: skip any further attributes and
            // doc lines, then the item itself.
            let mut k = at + "#[cfg(test)]".len();
            loop {
                let tail = rest[k..].trim_start();
                k = rest.len() - tail.len();
                if tail.starts_with("#[") {
                    k = rest[k..].find(']').map_or(rest.len(), |o| k + o + 1);
                } else if tail.starts_with("///") {
                    k = rest[k..].find('\n').map_or(rest.len(), |o| k + o + 1);
                } else {
                    break;
                }
            }
            rest = match (rest[k..].find(';'), rest[k..].find('{')) {
                // A block item (`mod`, `fn`, `impl`): ends with its block.
                (Some(semi), Some(open)) if open < semi => split_block(&rest[k + open..]).1,
                (Some(semi), _) => &rest[k + semi + 1..],
                (None, Some(open)) => split_block(&rest[k + open..]).1,
                (None, None) => "",
            };
        }
        out.push_str(rest);
        out
    }

    /// The offset of the first `#[cfg(test)]` in `text` that starts its line
    /// (only whitespace before it since the previous newline).
    fn item_test_attribute(text: &str) -> Option<usize> {
        text.match_indices("#[cfg(test)]")
            .find(|(at, _)| text[..*at].rsplit('\n').next().unwrap_or("").trim().is_empty())
            .map(|(at, _)| at)
    }

    /// `text` starting at `{`: the block, and what follows it.
    fn split_block(text: &str) -> (&str, &str) {
        let mut depth = 0usize;
        for (i, ch) in text.char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return (&text[..=i], &text[i + 1..]);
                    }
                }
                _ => {}
            }
        }
        (text, "")
    }

    use crate::stores::edit_cache::{self, EDIT_CACHE_TEST_LOCK};
    #[cfg(feature = "mostro")]
    use crate::stores::mostro::{self, admin_keys};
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
    use crate::stores::social::dms::LastDmSyncStoreStoreExt;
    use crate::stores::webbookmarks::WebBookmarksStoreStoreExt;
    use crate::stores::ui::emoji_store::{
        CustomEmojisStoreStoreExt, EmojiPackRefsStoreStoreExt, EmojiSetsStoreStoreExt,
    };
    #[cfg(feature = "cashu")]
    use crate::stores::cashu::{
        PendingMeltQuotesStoreStoreExt, PendingMintQuotesStoreStoreExt, WalletHistoryStoreStoreExt,
    };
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
        #[cfg(feature = "mostro")]
        ("mostro::admin_keys::ADMIN_KEYS", seed_admin_keys, admin_keys_cleared),
        #[cfg(feature = "mostro")]
        (
            "mostro::TRADE_UNREAD, MOSTRO_BACKGROUND_TOASTS, CHAT_UNREAD_BY_HISTORY, CHAT_TOTAL_UNREAD, creation_ledger::CREATION_LEDGER",
            seed_mostro_memory,
            mostro_memory_cleared,
        ),
        (
            "replaceable_publish::REBASED_MUTATIONS, LAST_PUBLISHED, MUTATION_LOCKS",
            crate::stores::replaceable_publish::account_state_test_hooks::seed,
            crate::stores::replaceable_publish::account_state_test_hooks::is_empty,
        ),
        (
            "list_backup_guard::IN_MEMORY_STATE, LIST_CONFLICT_ALERTS, LIST_BACKUP_VERSION",
            nostrblue_core::stores::list_backup_guard::account_state_test_hooks::seed,
            nostrblue_core::stores::list_backup_guard::account_state_test_hooks::is_empty,
        ),
        (
            "settings_store::SETTINGS, SETTINGS_STATE; sidebar_store::SIDEBAR_ITEMS, SIDEBAR_SLOT_COUNT, SIDEBAR_STATE; reactions_store::PREFERRED_REACTIONS, REACTIONS_STATE; p2p_settings::MOSTRO_SETTINGS, MOSTRO_SETTINGS_STATE; notifications::UNREAD_COUNT, NOTIFICATIONS_CHECKED_AT, LAST_PUBLISHED_AT",
            seed_nip78_preferences,
            nip78_preferences_cleared,
        ),
        (
            "user_prefs::USER_PREFS_EVENT_ID, LAST_PUBLISHED_EVENT_ID, USER_PREFS_STATE, MOSTRO_PREFS_EVENT_ID, LAST_PUBLISHED_MOSTRO_EVENT_ID, MOSTRO_PREFS_LOAD_STATE",
            seed_user_prefs_markers,
            user_prefs_markers_cleared,
        ),
        (
            "stories_store::STORIES, STORIES_LOADED; draft_store::PRIVATE_RELAYS, PRIVATE_RELAYS_LOADED; live_store::FOLLOWING_LIVE_STREAMS, FOLLOWING_LIVE_LOADED",
            seed_stories_and_private_relays,
            stories_and_private_relays_cleared,
        ),
        (
            "feeds::cache::OPTIMISTIC_FEED_INSERTS",
            seed_optimistic_feed_inserts,
            optimistic_feed_inserts_cleared,
        ),
        (
            "ui::emoji_store::CUSTOM_EMOJIS, EMOJI_SETS, EMOJI_PACK_REFS",
            seed_emoji_list,
            emoji_list_cleared,
        ),
        (
            "podcast_subscription::PODCAST_SUBS; webbookmarks::WEB_BOOKMARKS",
            seed_subscriptions_and_bookmarks,
            subscriptions_and_bookmarks_cleared,
        ),
        (
            "fitness_store::FITNESS_GOALS, PERSONAL_WORKOUTS, PERSONAL_WORKOUTS_LOADED",
            crate::stores::fitness_store::account_reset_test_hooks::seed,
            crate::stores::fitness_store::account_reset_test_hooks::is_cleared,
        ),
        (
            "channel_store::USER_PUBLIC_CHATS, USER_PUBLIC_CHATS_LOADED, HIDDEN_CHANNEL_MESSAGES, MUTED_CHANNEL_USERS",
            crate::stores::social::channel_store::account_reset_test_hooks::seed,
            crate::stores::social::channel_store::account_reset_test_hooks::is_cleared,
        ),
        (
            "group_store::GROUP_MEMBERSHIP_CACHE, MUTED_GROUPS, GROUP_PINNED_CACHE, GROUP_INITIALIZED",
            crate::stores::social::group_store::account_reset_test_hooks::seed,
            crate::stores::social::group_store::account_reset_test_hooks::is_cleared,
        ),
        (
            "audio::radio_favorites::RADIO_FAVORITES",
            seed_radio_favorites,
            radio_favorites_cleared,
        ),
        (
            "dvm_store::FAVORITE_DVMS",
            seed_favorite_dvms,
            favorite_dvms_cleared,
        ),
        (
            "shop_store::CART_TOTAL_SATS, SHOP_INITIALIZED; dms::LAST_DM_SYNC; ui::search_results_cache::SEARCH_RESULTS_CACHE",
            seed_interaction_caches,
            interaction_caches_cleared,
        ),
        (
            "code_store, recipe_store, citation_store, wiki_store, publication_store, quran_store (*_INITIALIZED)",
            seed_content_caches,
            content_caches_cleared,
        ),
        (
            "marmot_store + unified_messages (all 13 Marmot & Unified Chat signals)",
            seed_marmot_messages,
            marmot_messages_cleared,
        ),
        #[cfg(feature = "nests")]
        (
            "nest_room_store::NEST_ROOM",
            seed_nest_room,
            nest_room_cleared,
        ),
        (
            "auth_store::PASSWORD_PROMPT",
            seed_password_prompt,
            password_prompt_cleared,
        ),
        (
            "bookmarks::BOOKMARKED_EVENTS",
            seed_bookmarks,
            bookmarks_cleared,
        ),
        (
            "pinned_notes::PINNED_EVENTS",
            seed_pinned_notes,
            pinned_notes_cleared,
        ),
        (
            "pinned_communities::PINNED_COMMUNITIES",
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
        (
            "blossom_payment::BLOSSOM_PAYMENT_PROMPT, BLOSSOM_PAYMENT_PROOFS, ANSWERED_PROMPTS",
            crate::stores::media::blossom_payment::account_reset_test_hooks::seed,
            crate::stores::media::blossom_payment::account_reset_test_hooks::is_cleared,
        ),
        (
            "wave10 user-scoped caches: calendar MY_RSVPS_CACHE, community USER_PENDING_REQUESTS, topic SUBSCRIBED_TOPICS, music MUSIC_LIBRARY, profiles, DM_DELIVERY_STATUS, mostro RATINGS, REPOST_ORIGINALS, bible, pinboards, directory",
            seed_wave10_user_caches,
            wave10_user_caches_cleared,
        ),
        (
            "wave4 caches: DELETED_EVENTS, VANISHED_AUTHORS, FOLLOW_OUTBOX_PLAN, DM_OLDEST_WRAP_TS, DM_HAS_MORE_HISTORY, SESSION_SPAM_WINDOW, RELAY_PURPOSES",
            seed_wave4_caches,
            wave4_caches_cleared,
        ),
        (
            "scheduled_posts::SCHEDULED_POSTS_VERSION; back_navigation::ACCOUNT_SWITCHER_OPEN",
            seed_scheduled_and_switcher_state,
            scheduled_and_switcher_state_cleared,
        ),
        (
            "incoming_share::PENDING_INCOMING_SHARE, PENDING_SHARE_SEED",
            seed_incoming_share_state,
            incoming_share_state_cleared,
        ),
        (
            "search_history, mention_mru, gif_store, CHESS_LOBBY, deflock/places viewports",
            seed_session_aux_stores,
            session_aux_stores_cleared,
        ),
        (
            "pow_queue::POW_QUEUE_JOBS, user_status_store::USER_GENERAL_STATUSES",
            seed_wave5_stores,
            wave5_stores_cleared,
        ),
        (
            "privacy_lock::PRIVACY_LOCK_STATE, push_notifications::PUSH_RUNTIME_STATUS",
            seed_wave6_stores,
            wave6_stores_cleared,
        ),
        (
            "call_store::ACTIVE_CALL, CALL_WATCHER_INIT_SECS; lifecycle::CALL_OVERLAY_ACTIVE",
            seed_wave7_call_store,
            wave7_call_store_cleared,
        ),
        (
            "bolt12_store::BOLT12_OFFERS_CACHE",
            seed_wave8_bolt12_store,
            wave8_bolt12_store_cleared,
        ),
    ];

    #[cfg(feature = "cashu")]
    const FEATURE_LISTED: &[Check] = &[(
        "cashu::WALLET_STATUS, TERMS_ACCEPTED, MINT_OPERATION_LOCK, PROOF_EVENT_MAP, NUTZAP_*, \
         COUNTER_BACKUPS, WALLET_HISTORY, PENDING_MINT_QUOTES, PENDING_MELT_QUOTES",
        seed_cashu,
        cashu_cleared,
    )];
    #[cfg(not(feature = "cashu"))]
    const FEATURE_LISTED: &[Check] = &[];

    // The Google Drive backup flow exists only on the platforms that have it.
    #[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
    const PLATFORM_LISTED: &[Check] = &[(
        "auth_store::GOOGLE_BACKUP_STATE",
        seed_google_backup_state,
        google_backup_state_cleared,
    )];
    #[cfg(not(any(target_family = "wasm", feature = "mobile_platform")))]
    const PLATFORM_LISTED: &[Check] = &[];

    fn listed() -> impl Iterator<Item = Check> {
        LISTED
            .iter()
            .chain(FEATURE_LISTED.iter())
            .chain(PLATFORM_LISTED.iter())
            .copied()
    }

    #[cfg(feature = "mostro")]
    fn seed_admin_keys() {
        *admin_keys::ADMIN_KEYS.write() = Some(admin_keys::AdminKeys {
            keys: Keys::generate(),
        });
    }
    #[cfg(feature = "mostro")]
    fn admin_keys_cleared() -> bool {
        admin_keys::ADMIN_KEYS.peek().is_none()
    }

    /// The Mostro stores whose reset is a pure signal write, cleared by the
    /// registry's memory half. The creation ledger is the one that was
    /// missed: it had no reset, so it survived logout and was merged into the
    /// next account's ledger.
    #[cfg(feature = "mostro")]
    fn seed_mostro_memory() {
        *mostro::keys::MOSTRO_KEYS_VERSION.write() = 7;
        *mostro::TRADE_UNREAD.write() = 3;
        *mostro::ACTIVE_TRADE_VIEW_ID.write() = Some("order-seed".to_string());
        *mostro::ACTIVE_TRADE_CHAT_CHANNEL.write() =
            Some(("order-seed".to_string(), mostro::chat_read_state::PEER));
        *mostro::MOSTRO_BACKGROUND_TOASTS.write() = vec![("a".to_string(), "b".to_string())];
        *mostro::MOSTRO_OVERLAY_OPEN_COUNT.write() = 2;
        *mostro::MOSTRO_OVERLAY_DISMISS_NONCE.write() = 5;
        mostro::chat_read_state::record_incoming_unread("order-seed", mostro::chat_read_state::PEER);
        mostro::deeplink::set_pending_daemon_switch_prompt(
            mostro::deeplink::PendingDaemonSwitchPrompt {
                order_id: "11111111-1111-1111-1111-111111111111".to_string(),
                naddr: "naddr1seed".to_string(),
                current_pubkey: None,
                target_pubkey: "seed".to_string(),
                target_relays: vec!["wss://relay.example.com".to_string()],
            },
        );
        mostro::creation_ledger::append(mostro::creation_ledger::CreationLedgerEntry {
            order_id: "11111111-1111-1111-1111-111111111111".to_string(),
            role: mostro::trade_store::TradeRole::Maker,
            kind: "sell".to_string(),
            trade_index: Some(1),
            privacy_mode: false,
            my_trade_pubkey: None,
            daemon_pubkey: "seed".to_string(),
            created_at: 1,
            confirmed: true,
        });
        mostro::reputation_portability::SAVED_ATTESTATIONS.write().push(
            mostro::reputation_portability::SavedAttestation {
                event_id: "seed-att".to_string(),
                issuer_hex: "aa".repeat(32),
                destination_hex: "bb".repeat(32),
                subject: "seed".to_string(),
                reviews: 5,
                rating_hundredths: 490,
                since: 1000,
                created_at: 2000,
                expiration: 9999999999,
                event_json: "{}".to_string(),
                source_daemon_label: None,
            },
        );
        mostro::solver_dms::SOLVER_DMS.write().push(nostrblue_mostro::solver_dm::SolverDm {
            event_id: "seed-dm".to_string(),
            dispute_id: Some("11111111-1111-1111-1111-111111111111".to_string()),
            sender_pubkey: "aa".repeat(32),
            recipient_pubkey: "bb".repeat(32),
            subject: "handed off: test".to_string(),
            text: "handoff".to_string(),
            created_at: 1000,
            dismissed: false,
        });
        use crate::stores::entity_store::EntityStoreExt;
        mostro::solver_dms::SOLVER_DISPUTE_INFO_MAP
            .resolve()
            .insert_entry(
                "11111111-1111-1111-1111-111111111111".to_string(),
                mostro::solver_dms::CachedSolverDisputeInfo(mostro_core::prelude::SolverDisputeInfo {
                    id: uuid::Uuid::nil(),
                    kind: "sell".to_string(),
                    status: "dispute".to_string(),
                    hash: None,
                    preimage: None,
                    order_previous_status: "active".to_string(),
                    initiator_pubkey: "aa".repeat(32),
                    buyer_pubkey: None,
                    seller_pubkey: None,
                    initiator_full_privacy: false,
                    counterpart_full_privacy: false,
                    initiator_info: None,
                    counterpart_info: None,
                    premium: 0,
                    payment_method: "Strike".to_string(),
                    amount: 1000,
                    fiat_amount: 10,
                    fee: 0,
                    routing_fee: 0,
                    buyer_invoice: None,
                    invoice_held_at: 0,
                    taken_at: 0,
                    created_at: 1000,
                }),
            );
        mostro::health_store::upsert_health(nostrblue_mostro::health::DaemonHealth {
            daemon_pubkey: "aa".repeat(32),
            status: nostrblue_mostro::health::HealthStatus::Ok,
            checks: Vec::new(),
            escrow_mode: Some("lightning".to_string()),
            lnd_block_height: Some(890_000),
            lnd_synced_to_chain: Some(true),
            lnd_network: Some("mainnet".to_string()),
            maintenance_mode: false,
            mostro_version: Some("0.20.5".to_string()),
            instance_name: None,
            interval: Some(60),
            seq: 1,
            created_at: 1000,
            expiration: Some(1180),
        });
        mostro::pending_retry::stash(
            mostro::pending_retry::PendingRetryIntent::NewOrder {
                kind: "sell".to_string(),
                fiat_code: "USD".to_string(),
                fiat_amount: 100,
                min_amount: None,
                max_amount: None,
                sats_amount: 0,
                premium: 0,
                payment_method: "Zelle".to_string(),
                buyer_invoice: None,
                expires_at: None,
                cashu_mint_url: None,
            },
            "aa".repeat(32),
        );
        if let Ok(cfg) = mostro::MostroNodeConfig::new(
            "aa".repeat(32),
            vec!["wss://relay.mostro.network".to_string()],
            Some("Test".to_string()),
        ) {
            mostro::node_config::record_known_daemon(&cfg);
            *mostro::MOSTRO_NODE_CONFIG.write() = Some(cfg);
        }
        *mostro::MOSTRO_NODE_INFO.write() = Some(mostro::MostroNodeInfo::default());
        *mostro::P2P_TERMS_ACCEPTED.write() = Some(true);
        *mostro::P2P_TERMS_VERSION_ACCEPTED.write() = Some(1);
        *mostro::RESTORE_STATE.write() = mostro::RestoreState {
            stage: mostro::RestoreStage::Done,
            restored_count: 2,
            last_error: None,
            started_at: 1000,
        };
        mostro::NOTIFICATIONS.write().push(mostro::MostroNotification {
            id: "seed-notif".to_string(),
            order_id: None,
            dispute_id: None,
            daemon_pubkey: "aa".repeat(32),
            action_str: "pay-invoice".to_string(),
            title: "Seed".to_string(),
            body: "Seed".to_string(),
            created_at: 1000,
            read_at: None,
        });
    }
    #[cfg(feature = "mostro")]
    fn mostro_memory_cleared() -> bool {
        use crate::stores::entity_store::EntityStoreExt;
        *mostro::TRADE_UNREAD.peek() == 0
            && mostro::ACTIVE_TRADE_VIEW_ID.peek().is_none()
            && mostro::ACTIVE_TRADE_CHAT_CHANNEL.peek().is_none()
            && mostro::MOSTRO_BACKGROUND_TOASTS.peek().is_empty()
            && *mostro::MOSTRO_OVERLAY_OPEN_COUNT.peek() == 0
            && *mostro::MOSTRO_OVERLAY_DISMISS_NONCE.peek() == 0
            && *mostro::chat_read_state::CHAT_TOTAL_UNREAD.peek() == 0
            && mostro::chat_read_state::CHAT_UNREAD_BY_HISTORY
                .resolve()
                .snapshot_entries()
                .is_empty()
            && mostro::deeplink::PENDING_DAEMON_SWITCH_PROMPT.peek().is_none()
            && mostro::creation_ledger::CREATION_LEDGER.peek().is_empty()
            && mostro::reputation_portability::SAVED_ATTESTATIONS.peek().is_empty()
            && mostro::solver_dms::SOLVER_DMS.peek().is_empty()
            && mostro::solver_dms::SOLVER_DISPUTE_INFO_MAP
                .resolve()
                .snapshot_entries()
                .is_empty()
            && mostro::health_store::DAEMON_HEALTH
                .resolve()
                .snapshot_entries()
                .is_empty()
            && mostro::trade_store::TRADE_REGISTRY
                .resolve()
                .snapshot_entries()
                .is_empty()
            && mostro::TRADES.peek().is_empty()
            && *mostro::trade_store::TRADES_LIST_VERSION.peek() == 0
            && mostro::NOTIFICATIONS.peek().is_empty()
            && mostro::MOSTRO_NODE_CONFIG.peek().is_none()
            && mostro::MOSTRO_NODE_INFO.peek().is_none()
            && mostro::KNOWN_DAEMONS
                .resolve()
                .snapshot_entries()
                .is_empty()
            && mostro::P2P_TERMS_ACCEPTED.peek().is_none()
            && mostro::P2P_TERMS_VERSION_ACCEPTED.peek().is_none()
            && mostro::RESTORE_STATE.peek().stage == mostro::RestoreStage::Idle
            && mostro::pending_retry::PENDING_TRADE_RETRY.peek().is_none()
            && *mostro::keys::MOSTRO_KEYS_VERSION.peek() == 0
    }

    fn seed_bookmarks() {
        use crate::stores::entity_store::EntityStoreExt;
        *bookmarks::BOOKMARKED_EVENTS.resolve().data().write() = vec!["aa".repeat(32)];
        bookmarks::BOOKMARKED_PRIVATE_SET
            .resolve()
            .insert_entry("31922:seed:ev".to_string(), true);
    }
    fn bookmarks_cleared() -> bool {
        use crate::stores::entity_store::EntityStoreExt;
        bookmarks::get_bookmarks_count() == 0
            && bookmarks::BOOKMARKED_PRIVATE_SET
                .resolve()
                .snapshot_entries()
                .is_empty()
    }

    fn seed_pinned_notes() {
        *pinned_notes::PINNED_EVENTS.resolve().data().write() = vec!["bb".repeat(32)];
    }
    fn pinned_notes_cleared() -> bool {
        pinned_notes::get_pinned_count() == 0
    }

    fn seed_pinned_communities() {
        *pinned_communities::PINNED_COMMUNITIES.resolve().data().write() =
            vec!["34550:cc:seed".to_string()];
    }
    fn pinned_communities_cleared() -> bool {
        pinned_communities::get_pinned_communities_count() == 0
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
                .lock()
                .unwrap_or_else(|e| e.into_inner())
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
            dm_relays_updated_at: 1,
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
        use crate::stores::entity_store::EntityStoreExt;
        use crate::stores::media::blossom_store::BlossomSyncQueueStoreStoreExt;

        *blossom_store::BLOSSOM_SERVERS.resolve().data().write() =
            vec!["https://blossom.example".to_string()];
        *blossom_store::SERVERS_LOADED.write() = true;
        *blossom_store::BLOSSOM_SERVERS_REMOTE_FOUND.write() = true;
        blossom_store::SERVER_HEALTH.resolve().insert_entry(
            "https://blossom.example".to_string(),
            blossom_store::ServerHealthInfo {
                url: "https://blossom.example".to_string(),
                health: blossom_store::ServerHealth::Online { rtt_ms: 42 },
                capabilities: Default::default(),
                checked_at: 1,
            },
        );
        *blossom_store::MEDIA_ITEMS.write() = vec![blossom_store::MediaItem {
            sha256: "00".repeat(32),
            mime_type: "image/png".to_string(),
            url: "https://blossom.example/00.png".to_string(),
            size: 1,
            uploaded: 1,
            mirrors: Vec::new(),
            presence: Vec::new(),
            nip94: Vec::new(),
            magnet: None,
            infohash: None,
            ipfs: None,
            is_encrypted: false,
            hls_segments: Vec::new(),
        }];
        *blossom_store::MEDIA_LOADING.write() = true;
        *blossom_store::MEDIA_ERROR.write() = Some("seed".to_string());
        *blossom_store::LAST_FETCH_TIME.write() = 42;
        blossom_store::REFERENCED_BLOBS.write().insert("00".repeat(32));
        *blossom_store::BLOSSOM_PREFS.write() = blossom_store::BlossomPrefsData {
            optimization_mode: blossom_store::BlossomOptimizationMode::RawOriginal,
            trusted_media_server: Some("https://blossom.example".to_string()),
            use_local_blossom_cache: false,
            view_mode: blossom_store::BlossomViewMode::Table,
            zoom_density: blossom_store::BlossomZoomDensity::Large,
        };
        *blossom_store::MEDIA_OPTIMIZATION_ENABLED.write() = false;
        blossom_store::BLOSSOM_SYNC_QUEUE
            .resolve()
            .jobs()
            .write()
            .push(blossom_store::sync_queue::BlossomSyncJob {
                id: "seed".to_string(),
                sha256: "00".repeat(32),
                target_server: "https://mirror.example".to_string(),
                label: "seed".to_string(),
                status: blossom_store::BlossomSyncJobStatus::Queued,
            });
    }
    fn blossom_cleared() -> bool {
        use crate::stores::entity_store::EntityStoreExt;
        use crate::stores::media::blossom_store::BlossomSyncQueueStoreStoreExt;

        let servers = blossom_store::get_servers();
        servers.len() == 1
            && servers[0] == blossom_store::DEFAULT_SERVER
            && !*blossom_store::SERVERS_LOADED.peek()
            && !*blossom_store::BLOSSOM_SERVERS_REMOTE_FOUND.peek()
            && blossom_store::SERVER_HEALTH
                .resolve()
                .peek_entry("https://blossom.example")
                .is_none()
            && blossom_store::MEDIA_ITEMS.peek().is_empty()
            && !*blossom_store::MEDIA_LOADING.peek()
            && blossom_store::MEDIA_ERROR.peek().is_none()
            && *blossom_store::LAST_FETCH_TIME.peek() == 0
            && blossom_store::REFERENCED_BLOBS.peek().is_empty()
            && *blossom_store::BLOSSOM_PREFS.peek() == blossom_store::BlossomPrefsData::default()
            && *blossom_store::MEDIA_OPTIMIZATION_ENABLED.peek()
            && blossom_store::BLOSSOM_SYNC_QUEUE
                .resolve()
                .jobs()
                .peek()
                .is_empty()
    }

    #[cfg(feature = "cashu")]
    fn seed_cashu() {
        use crate::stores::entity_store::EntityStoreExt;
        *cashu::WALLET_STATUS.write() = cashu::WalletStatus::Loading;
        *cashu::SEED_RECOVERY_IN_PROGRESS.write() = true;
        *cashu::SEED_RECOVERY_STATUS.write() = Some("seed".to_string());
        *cashu::TERMS_ACCEPTED.write() = Some(true);
        cashu::signals::MINT_CAPABILITIES.resolve().insert_entry(
            "https://mint.example".to_string(),
            cashu::signals::MintCapabilities {
                supported_units: vec!["sat".to_string(), "usd".to_string()],
                mint_methods: vec![("bolt11".to_string(), "usd".to_string())],
                melt_methods: vec![("bolt11".to_string(), "usd".to_string())],
                mpp_methods: Vec::new(),
                fetched_at: 1,
            },
        );
        cashu::MINT_OPERATION_LOCK.with_mut(|locks| {
            locks.insert("https://mint.example".to_string());
        });
        cashu::PROOF_EVENT_MAP
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert("proof-secret".to_string(), "event-id".to_string());
        *cashu::NUTZAP_ENABLED.write() = true;
        *cashu::NUTZAP_SUBSCRIPTION_ACTIVE.write() = true;
        *cashu::NUTZAP_AUTO_REDEEM.write() = false;
        cashu::mpp::MINT_MPP_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert("https://mint.example".to_string(), (1.0, true));
        // The wallet's own record: the proof counters it kept for its mints,
        // its history and the quotes it was waiting on.
        *cashu::COUNTER_BACKUPS.write() = vec![cashu::CounterBackup {
            mint_url: "https://mint.example".to_string(),
            counters: vec![("keyset".to_string(), 7)],
            created_at: 1,
        }];
        *cashu::WALLET_HISTORY.resolve().data().write() = vec![cashu::HistoryItem {
            event_id: "event-id".to_string(),
            direction: nostr::nips::nip60::TransactionDirection::In,
            amount: 1,
            unit: "sat".to_string(),
            created_at: 1,
            created_tokens: Vec::new(),
            destroyed_tokens: Vec::new(),
            redeemed_events: Vec::new(),
        }];
        *cashu::PENDING_MINT_QUOTES.resolve().data().write() = vec![cashu::MintQuoteInfo {
            quote_id: "mint-quote".to_string(),
            invoice: "lnbc1seed".to_string(),
            amount: 1,
            expiry: None,
            mint_url: "https://mint.example".to_string(),
            unit: "sat".to_string(),
        }];
        *cashu::PENDING_MELT_QUOTES.resolve().data().write() = vec![cashu::MeltQuoteInfo {
            quote_id: "melt-quote".to_string(),
            invoice: "lnbc1seed".to_string(),
            amount: 1,
            fee_reserve: 1,
            mint_url: "https://mint.example".to_string(),
            expiry: None,
            unit: "sat".to_string(),
        }];
        cashu::offline_receive::PENDING_OFFLINE_TOKENS.write().push(
            cashu::offline_receive::PendingOfflineToken {
                id: "offline-seed".to_string(),
                token_string: "cashuAseed".to_string(),
                mint_url: "https://mint.example".to_string(),
                value: 1,
                stored_at: 1,
                unit: "sat".to_string(),
                preimages: Vec::new(),
                require_dleq: true,
            },
        );
        let wait_keys = Keys::generate();
        cashu::signals::PENDING_PAYMENT_REQUESTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                "req-seed".to_string(),
                cashu::types::NostrPaymentWaitInfo {
                    request_id: "req-seed".to_string(),
                    secret_key: wait_keys.secret_key().clone(),
                    relays: vec!["wss://relay.example".to_string()],
                    pubkey: wait_keys.public_key(),
                    expected_amount: Some(100),
                    accepted_mints: vec!["https://mint.example".to_string()],
                    unit: nostrblue_protocol::cashu_types::CashuCurrencyUnit::Sat,
                },
            );
    }
    #[cfg(feature = "cashu")]
    fn cashu_cleared() -> bool {
        use crate::stores::entity_store::EntityStoreExt;
        matches!(
            *cashu::WALLET_STATUS.peek(),
            cashu::WalletStatus::Uninitialized
        ) && !*cashu::SEED_RECOVERY_IN_PROGRESS.peek()
            && cashu::SEED_RECOVERY_STATUS.peek().is_none()
            && cashu::TERMS_ACCEPTED.peek().is_none()
            && cashu::signals::MINT_CAPABILITIES
                .resolve()
                .peek_entry("https://mint.example")
                .is_none()
            && cashu::MINT_OPERATION_LOCK.peek().is_empty()
            && cashu::PROOF_EVENT_MAP
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
            && !*cashu::NUTZAP_ENABLED.peek()
            && !*cashu::NUTZAP_SUBSCRIPTION_ACTIVE.peek()
            && *cashu::NUTZAP_AUTO_REDEEM.peek()
            && cashu::mpp::MINT_MPP_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
            && cashu::COUNTER_BACKUPS.peek().is_empty()
            && cashu::WALLET_HISTORY.resolve().data().peek().is_empty()
            && cashu::PENDING_MINT_QUOTES.resolve().data().peek().is_empty()
            && cashu::PENDING_MELT_QUOTES.resolve().data().peek().is_empty()
            && cashu::offline_receive::PENDING_OFFLINE_TOKENS.peek().is_empty()
            && cashu::signals::PENDING_PAYMENT_REQUESTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
    }

    // ── Seeds for the entries added with the Phase 1 registry completion ──

    fn seed_nip78_preferences() {
        *crate::stores::settings_store::SETTINGS.write() = crate::stores::settings_store::AppSettings {
            theme: "seed-theme".to_string(),
            ..Default::default()
        };
        *crate::stores::settings_store::SETTINGS_STATE.write() = Nip78LoadState::Loaded;
        *crate::stores::settings_store::PUBLISH_CLIENT_TAG_SAVE_PENDING.write() = Some(false);
        *crate::stores::settings_store::SETTINGS_ERROR.write() = Some("seed err".to_string());
        *crate::stores::settings_store::SETTINGS_LOADING.write() = true;
        crate::stores::media::open_lightbox(
            vec![crate::stores::media::LightboxImage::simple(
                "blob:seed-dm-image".to_string(),
                None,
            )],
            0,
        );
        crate::stores::sidebar_store::SIDEBAR_ITEMS.write().clear();
        *crate::stores::sidebar_store::SIDEBAR_SLOT_COUNT.write() = 3;
        *crate::stores::sidebar_store::FAST_PASS_PREFS.write() =
            crate::stores::sidebar_store::FastPassPreferencesData {
                items: vec!["recipes".to_string()],
                max_slots: 6,
            };
        *crate::stores::sidebar_store::SIDEBAR_STATE.write() = Nip78LoadState::Loaded;
        *crate::stores::create_menu_store::CREATE_MENU_PREFS.write() =
            crate::stores::create_menu_store::CreateMenuPreferencesData {
                context_aware: false,
                ..Default::default()
            };
        crate::stores::reactions_store::PREFERRED_REACTIONS.write().clear();
        *crate::stores::reactions_store::REACTIONS_STATE.write() = Nip78LoadState::Loaded;
        #[cfg(feature = "mostro")]
        {
            *crate::stores::p2p_settings::MOSTRO_SETTINGS.write() =
                crate::stores::p2p_settings::MostroSettings {
                    default_fiat_code: Some("EUR".to_string()),
                    ..Default::default()
                };
            *crate::stores::p2p_settings::MOSTRO_SETTINGS_STATE.write() = Nip78LoadState::Loaded;
        }
        *crate::stores::notifications::UNREAD_COUNT.write() = 3;
        *crate::stores::notifications::NOTIFICATIONS_CHECKED_AT.write() = 123;
        *crate::stores::notifications::PREVIOUS_CHECKED_AT.write() = 100;
        *crate::stores::notifications::LAST_PUBLISHED_AT.write() = 456;
    }
    fn nip78_preferences_cleared() -> bool {
        *crate::stores::settings_store::SETTINGS.peek()
            == crate::stores::settings_store::AppSettings::default()
            && *crate::stores::settings_store::SETTINGS_STATE.peek() == Nip78LoadState::default()
            && crate::stores::settings_store::PUBLISH_CLIENT_TAG_SAVE_PENDING
                .peek()
                .is_none()
            && crate::stores::settings_store::SETTINGS_ERROR.peek().is_none()
            && !*crate::stores::settings_store::SETTINGS_LOADING.peek()
            && !crate::stores::media::LIGHTBOX_STATE.peek().is_open
            && crate::stores::media::LIGHTBOX_STATE.peek().images.is_empty()
            && *crate::stores::sidebar_store::SIDEBAR_ITEMS.peek()
                == crate::stores::sidebar_store::default_sidebar_items()
            && *crate::stores::sidebar_store::SIDEBAR_SLOT_COUNT.peek()
                == crate::stores::sidebar_store::DEFAULT_MAIN_SIDEBAR_SLOTS
            && *crate::stores::sidebar_store::FAST_PASS_PREFS.peek()
                == crate::stores::sidebar_store::FastPassPreferencesData::default()
            && *crate::stores::sidebar_store::SIDEBAR_STATE.peek() == Nip78LoadState::default()
            && *crate::stores::create_menu_store::CREATE_MENU_PREFS.peek()
                == crate::stores::create_menu_store::CreateMenuPreferencesData::default()
            && *crate::stores::reactions_store::PREFERRED_REACTIONS.peek()
                == crate::stores::reactions_store::default_reactions()
            && *crate::stores::reactions_store::REACTIONS_STATE.peek() == Nip78LoadState::default()
            && {
                #[cfg(feature = "mostro")]
                {
                    *crate::stores::p2p_settings::MOSTRO_SETTINGS.peek()
                        == crate::stores::p2p_settings::MostroSettings::default()
                        && *crate::stores::p2p_settings::MOSTRO_SETTINGS_STATE.peek()
                            == Nip78LoadState::default()
                }
                #[cfg(not(feature = "mostro"))]
                {
                    true
                }
            }
            && *crate::stores::notifications::UNREAD_COUNT.peek() == 0
            && *crate::stores::notifications::NOTIFICATIONS_CHECKED_AT.peek() == 0
            && *crate::stores::notifications::PREVIOUS_CHECKED_AT.peek() == 0
            && *crate::stores::notifications::LAST_PUBLISHED_AT.peek() == 0
    }

    fn seed_wave5_stores() {
        use crate::stores::entity_store::EntityStoreExt;
        crate::stores::pow_queue::POW_QUEUE_JOBS
            .write()
            .push(crate::stores::pow_queue::PowJobSnapshot {
                id: "test-job".to_string(),
                label: "Test PoW".to_string(),
                target_difficulty: 12,
                status: crate::stores::pow_queue::PowJobStatus::Mining,
                hashes_computed: 42,
                hashes_per_sec: 1000,
                eta_secs: Some(1),
                started_at_secs: 1_700_000_000,
                finished_at_secs: None,
            });
        crate::stores::social::user_status_store::USER_GENERAL_STATUSES
            .resolve()
            .insert_entry(
                "aa".repeat(32),
                Some(crate::stores::social::user_status_store::UserGeneralStatus {
                    content: "Testing".to_string(),
                    url: None,
                    expiration: None,
                    created_at: 1_700_000_000,
                }),
            );
    }

    fn wave5_stores_cleared() -> bool {
        use crate::stores::entity_store::EntityStoreExt;
        crate::stores::pow_queue::POW_QUEUE_JOBS.peek().is_empty()
            && crate::stores::social::user_status_store::USER_GENERAL_STATUSES
                .resolve()
                .peek_entry(&"aa".repeat(32))
                .is_none()
    }

    fn seed_wave6_stores() {
        crate::stores::privacy_lock::PRIVACY_LOCK_STATE
            .write()
            .app_unlocked_at_secs = Some(1_700_000_000);
        crate::services::push_notifications::PUSH_RUNTIME_STATUS
            .write()
            .last_error = Some("seed error".to_string());
    }

    fn wave6_stores_cleared() -> bool {
        crate::stores::privacy_lock::PRIVACY_LOCK_STATE
            .peek()
            .app_unlocked_at_secs
            .is_none()
            && crate::services::push_notifications::PUSH_RUNTIME_STATUS
                .peek()
                .last_error
                .is_none()
    }

    fn seed_wave7_call_store() {
        crate::stores::call_store::ACTIVE_CALL.write().phase =
            crate::stores::call_store::CallPhase::IncomingCall;
        *crate::stores::call_store::CALL_WATCHER_INIT_SECS.write() = 1_770_000_000;
        *nostrblue_core::lifecycle::CALL_OVERLAY_ACTIVE.write() = true;
    }

    fn wave7_call_store_cleared() -> bool {
        crate::stores::call_store::ACTIVE_CALL.peek().phase
            == crate::stores::call_store::CallPhase::Idle
            && *crate::stores::call_store::CALL_WATCHER_INIT_SECS.peek() == 0
            && !*nostrblue_core::lifecycle::CALL_OVERLAY_ACTIVE.peek()
    }

    fn seed_wave8_bolt12_store() {
        crate::stores::bolt12_store::store_cached_bolt12_offers(
            &"a".repeat(64),
            vec!["lno1qqqq".to_string()],
        );
    }

    fn wave8_bolt12_store_cleared() -> bool {
        crate::stores::bolt12_store::peek_cached_bolt12_offers(&"a".repeat(64)).is_none()
    }

    fn seed_user_prefs_markers() {
        use crate::stores::user_prefs;
        let id = || Some(EventId::from_slice(&[7; 32]).unwrap());
        *user_prefs::USER_PREFS_EVENT_ID.write() = id();
        *user_prefs::USER_PREFS_CREATED_AT.write() = Some(12345);
        *user_prefs::LAST_PUBLISHED_EVENT_ID.write() = id();
        *user_prefs::USER_PREFS_STATE.write() = Nip78LoadState::Loaded;
        *user_prefs::MOSTRO_PREFS_EVENT_ID.write() = id();
        *user_prefs::MOSTRO_PREFS_CREATED_AT.write() = Some(12345);
        *user_prefs::LAST_PUBLISHED_MOSTRO_EVENT_ID.write() = id();
        *user_prefs::MOSTRO_PREFS_LOAD_STATE.write() = Nip78LoadState::Loaded;
    }
    fn user_prefs_markers_cleared() -> bool {
        use crate::stores::user_prefs;
        user_prefs::USER_PREFS_EVENT_ID.peek().is_none()
            && user_prefs::USER_PREFS_CREATED_AT.peek().is_none()
            && user_prefs::LAST_PUBLISHED_EVENT_ID.peek().is_none()
            && *user_prefs::USER_PREFS_STATE.peek() == Nip78LoadState::default()
            && user_prefs::MOSTRO_PREFS_EVENT_ID.peek().is_none()
            && user_prefs::MOSTRO_PREFS_CREATED_AT.peek().is_none()
            && user_prefs::LAST_PUBLISHED_MOSTRO_EVENT_ID.peek().is_none()
            && *user_prefs::MOSTRO_PREFS_LOAD_STATE.peek() == Nip78LoadState::default()
    }

    fn seed_stories_and_private_relays() {
        use crate::stores::entity_store::EntityStoreExt;
        *crate::stores::stories_store::STORIES.write() = vec![crate::stores::stories_store::StoryGroup {
            author: "npub1seed".to_string(),
            stories: Vec::new(),
        }];
        *crate::stores::stories_store::STORIES_LOADED.write() = true;
        *crate::stores::stories_store::receipts::STORY_VIEWS_REVISION.write() = 7;
        *crate::stores::close_friends_store::CLOSE_FRIENDS_MEMBERS.write() =
            vec!["aa".repeat(32)];
        *crate::stores::close_friends_store::CLOSE_FRIENDS_REVISION.write() = 3;
        *crate::stores::draft_store::PRIVATE_RELAYS.write() = vec!["wss://private.example".to_string()];
        *crate::stores::draft_store::PRIVATE_RELAYS_LOADED.write() = true;
        let seed_live = EventBuilder::new(nostr::event::Kind::LiveEvent, "")
            .tag(nostr::event::Tag::identifier("seed-live"))
            .finalize(&Keys::generate())
            .unwrap();
        *crate::stores::social::live_store::FOLLOWING_LIVE_STREAMS.write() = vec![seed_live];
        *crate::stores::social::live_store::FOLLOWING_LIVE_LOADED.write() = true;
        *crate::stores::social::live_store::FOLLOWING_LIVE_NESTS_LOADED.write() = true;
        crate::stores::video_store::set_verts_playlist_handoff(
            crate::stores::video_store::VertsPlaylistHandoff {
                source: crate::stores::video_store::VertsSessionSource::Discover,
                events: Vec::new(),
                initial_index: 0,
                has_more: false,
                oldest_timestamp: None,
                back_route: None,
            },
        );
        *crate::stores::video_store::VIDEO_OPEN_FEED_WOT_ONLY.write() = true;
        crate::stores::video_store::BROKEN_VIDEO_REGISTRY
            .resolve()
            .insert_entry("seed-broken-video".to_string(), 1_700_000_000);
        nostrblue_video_live::stores::verts_prefetch::VERTS_SLOT_OVERRIDE_URLS
            .resolve()
            .insert_entry(
                "https://cdn.example.com/seed.mp4".to_string(),
                "blob:seed".to_string(),
            );
    }
    fn stories_and_private_relays_cleared() -> bool {
        use crate::stores::entity_store::EntityStoreExt;
        crate::stores::stories_store::STORIES.peek().is_empty()
            && !*crate::stores::stories_store::STORIES_LOADED.peek()
            && *crate::stores::stories_store::receipts::STORY_VIEWS_REVISION.peek() == 0
            && crate::stores::close_friends_store::CLOSE_FRIENDS_MEMBERS
                .peek()
                .is_empty()
            && *crate::stores::close_friends_store::CLOSE_FRIENDS_REVISION.peek() == 0
            && crate::stores::draft_store::PRIVATE_RELAYS.peek().is_empty()
            && !*crate::stores::draft_store::PRIVATE_RELAYS_LOADED.peek()
            && crate::stores::social::live_store::FOLLOWING_LIVE_STREAMS.peek().is_empty()
            && !*crate::stores::social::live_store::FOLLOWING_LIVE_LOADED.peek()
            && crate::stores::social::live_store::FOLLOWING_LIVE_NESTS.peek().is_empty()
            && !*crate::stores::social::live_store::FOLLOWING_LIVE_NESTS_LOADED.peek()
            && crate::stores::video_store::VERTS_PLAYLIST_HANDOFF.peek().is_none()
            && crate::stores::video_store::VERTS_EDIT_DRAFT_HANDOFF.peek().is_none()
            && !*crate::stores::video_store::VIDEO_OPEN_FEED_WOT_ONLY.peek()
            && crate::stores::video_store::BROKEN_VIDEO_REGISTRY
                .resolve()
                .snapshot_entries()
                .is_empty()
            && nostrblue_video_live::stores::verts_prefetch::VERTS_SLOT_OVERRIDE_URLS
                .resolve()
                .snapshot_entries()
                .is_empty()
    }

    /// The account's own post, waiting for the relays to echo it back. It
    /// used to stay in the feeds after logout, marked pending.
    fn seed_optimistic_feed_inserts() {
        let note = EventBuilder::new(nostr::event::Kind::TextNote, "seed")
            .finalize(&Keys::generate())
            .unwrap();
        crate::feeds::cache::push_optimistic_feed_item(crate::utils::FeedItem::original(
            note,
        ));
    }
    fn optimistic_feed_inserts_cleared() -> bool {
        crate::feeds::cache::OPTIMISTIC_FEED_INSERTS.peek().is_empty()
    }

    /// The account's emoji list. A toggle republishes it from memory, so it
    /// used to carry the previous account's emojis into the next account's
    /// first change.
    fn seed_emoji_list() {
        use crate::stores::ui::emoji_store as emoji;
        emoji::CUSTOM_EMOJIS.resolve().data().write().push(emoji::CustomEmoji {
            shortcode: "seed".to_string(),
            image_url: "https://example.test/seed.png".to_string(),
        });
        emoji::EMOJI_SETS.resolve().data().write().push(emoji::EmojiSet {
            identifier: "seed".to_string(),
            name: None,
            emojis: Vec::new(),
            author: "npub1seed".to_string(),
            picture: None,
            about: None,
        });
        emoji::EMOJI_PACK_REFS.resolve().data().write().push(emoji::EmojiPackReference {
            coordinate: "30030:npub1seed:seed".to_string(),
            identifier: "seed".to_string(),
            author: "npub1seed".to_string(),
        });
        *emoji::RECENT_EMOJIS.write() = vec!["🧪".to_string()];
    }
    fn emoji_list_cleared() -> bool {
        use crate::stores::ui::emoji_store as emoji;
        emoji::CUSTOM_EMOJIS.resolve().data().peek().is_empty()
            && emoji::EMOJI_SETS.resolve().data().peek().is_empty()
            && emoji::EMOJI_PACK_REFS.resolve().data().peek().is_empty()
            && *emoji::RECENT_EMOJIS.peek() == emoji::default_recent_emojis()
    }

    fn seed_subscriptions_and_bookmarks() {
        #[cfg(feature = "podcasts")]
        {
            crate::stores::podcast_subscription::PODCAST_SUBS.write().loaded = true;
        }
        let bookmark = EventBuilder::new(nostr::event::Kind::TextNote, "seed")
            .finalize(&Keys::generate())
            .unwrap();
        crate::stores::webbookmarks::WEB_BOOKMARKS
            .resolve()
            .data()
            .write()
            .push(bookmark);
    }
    fn subscriptions_and_bookmarks_cleared() -> bool {
        #[cfg(feature = "podcasts")]
        let podcasts_ok = {
            let subs = crate::stores::podcast_subscription::PODCAST_SUBS.read();
            !subs.loaded && subs.subscriptions.is_empty()
        };
        #[cfg(not(feature = "podcasts"))]
        let podcasts_ok = true;
        podcasts_ok
            && crate::stores::webbookmarks::WEB_BOOKMARKS
                .resolve()
                .data()
                .read()
                .is_empty()
    }

    fn seed_radio_favorites() {
        *crate::stores::audio::radio_favorites::RADIO_FAVORITES.write() =
            crate::stores::audio::radio_favorites::RadioFavoritesState {
                favorites: std::collections::HashSet::from(["31237:pubkey:seed".to_string()]),
                ..Default::default()
            };
    }
    fn radio_favorites_cleared() -> bool {
        *crate::stores::audio::radio_favorites::RADIO_FAVORITES.peek()
            == crate::stores::audio::radio_favorites::RadioFavoritesState::default()
    }

    fn seed_favorite_dvms() {
        *crate::stores::dvm_store::FAVORITE_DVMS.write() = vec!["pubkey:feed".to_string()];
        *crate::stores::dvm_store::SELECTED_DVM_PROVIDER.write() =
            Some(nostr::prelude::Keys::generate().public_key());
        *crate::stores::dvm_store::DVM_FEED_LOADING.write() = true;
        *crate::stores::dvm_store::DVM_FEED_ERROR.write() = Some("err".to_string());
        *crate::stores::dvm_store::DVM_FEED_STATUS.write() =
            crate::stores::dvm_store::DvmJobStatus::WaitingForResponse;
    }
    fn favorite_dvms_cleared() -> bool {
        crate::stores::dvm_store::FAVORITE_DVMS.peek().is_empty()
            && crate::stores::dvm_store::SELECTED_DVM_PROVIDER.peek().is_none()
            && crate::stores::dvm_store::DVM_FEED_EVENTS.peek().is_empty()
            && !*crate::stores::dvm_store::DVM_FEED_LOADING.peek()
            && crate::stores::dvm_store::DVM_FEED_ERROR.peek().is_none()
            && *crate::stores::dvm_store::DVM_FEED_STATUS.peek()
                == crate::stores::dvm_store::DvmJobStatus::Idle
    }

    fn seed_interaction_caches() {
        #[cfg(feature = "marketplace")]
        {
            *crate::stores::shop_store::CART_TOTAL_SATS.write() = 5;
            *crate::stores::shop_store::SHOP_INITIALIZED.write() = true;
        }
        *crate::stores::dms::LAST_DM_SYNC.resolve().data().write() =
            nostr::types::Timestamp::from(1_700_000_000);
        crate::stores::ui::search_results_cache::SEARCH_RESULTS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert("seed".to_string(), Default::default());
    }
    fn interaction_caches_cleared() -> bool {
        #[cfg(feature = "marketplace")]
        let shop_ok = *crate::stores::shop_store::CART_TOTAL_SATS.peek() == 0
            && !*crate::stores::shop_store::SHOP_INITIALIZED.peek();
        #[cfg(not(feature = "marketplace"))]
        let shop_ok = true;
        shop_ok
            && *crate::stores::dms::LAST_DM_SYNC.resolve().data().read()
                == nostr::types::Timestamp::from(0)
            && crate::stores::ui::search_results_cache::SEARCH_RESULTS_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
    }

    /// One sentinel per store: the `*_INITIALIZED` flag each clear function
    /// resets.
    fn seed_content_caches() {
        #[cfg(feature = "code_hosting")]
        {
            crate::stores::code_store::STARRED_REPOS
                .write()
                .insert("30617:seed:repo".to_string());
        }
        crate::stores::recipe_store::KITCHEN_KEEPERS
            .write()
            .recipe_coords
            .push("30023:seed:recipe".to_string());
        *crate::stores::citation_store::CITATION_STORE_INITIALIZED.write() = true;
        *crate::stores::wiki_store::WIKI_CACHE_REVISION.write() = 1;
        let pub_ev = EventBuilder::new(nostr::event::Kind::Custom(30040), "")
            .tag(Tag::identifier("seed-pub"))
            .finalize(&Keys::generate())
            .unwrap();
        if let Some(idx) = crate::stores::publication_store::parse_publication_index(&pub_ev) {
            crate::stores::publication_store::cache_publication(idx);
        }
        #[cfg(feature = "scripture")]
        {
            crate::routes::faith_split::ensure_faith_chunk_initialized_for_test();
            *crate::stores::quran_store::QURAN_STORE_INITIALIZED.write() = true;
            *crate::stores::faith_store::PRIVATE_HIGHLIGHTS_LOADED.write() = true;
        }
    }
    fn content_caches_cleared() -> bool {
        #[cfg(feature = "code_hosting")]
        let code_ok = crate::stores::code_store::STARRED_REPOS.peek().is_empty();
        #[cfg(not(feature = "code_hosting"))]
        let code_ok = true;
        #[cfg(feature = "scripture")]
        let quran_ok = !*crate::stores::quran_store::QURAN_STORE_INITIALIZED.peek()
            && !*crate::stores::faith_store::PRIVATE_HIGHLIGHTS_LOADED.peek();
        #[cfg(not(feature = "scripture"))]
        let quran_ok = true;
        code_ok
            && crate::stores::recipe_store::KITCHEN_KEEPERS
                .peek()
                .recipe_coords
                .is_empty()
            && !*crate::stores::citation_store::CITATION_STORE_INITIALIZED.peek()
            && *crate::stores::wiki_store::WIKI_CACHE_REVISION.peek() == 0
            && crate::stores::publication_store::PUBLICATIONS_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
            && quran_ok
    }

    fn seed_marmot_messages() {
        use crate::stores::entity_store::EntityStoreExt;
        use nostrblue_core::lifecycle::{
            MARMOT_DEVICE_SYNC_PROGRESS, MARMOT_GROUP_ALERTS, MARMOT_GROUP_HAS_OLDER,
            MARMOT_HISTORY_NOTICES, MARMOT_IMPORT_STATE, MARMOT_MESSAGES_REVISION, MARMOT_OPTED_IN,
            MARMOT_PAIRING_STATUS, MARMOT_PEER_PQ_ALERTS, MARMOT_PENDING_SENDS,
            MARMOT_PUSH_GOSSIP_STATUS, MARMOT_READINESS_STATE, MARMOT_REJOIN_STATUS,
            MARMOT_SIGN_IN_ALERTS,
            MarmotDeviceSyncProgress, MarmotGroupRejoinStatus, MarmotHistoryImportState,
            MarmotHistoryNotice, MarmotPendingSend, MarmotPendingSendState, MarmotReadinessState,
            MarmotSignInAlertsStore, UNIFIED_CHAT_INDEX, UNIFIED_CHAT_ROWS, UnifiedChatIndexEntry,
            UnifiedChatRow,
        };
        use nostrblue_protocol::marmot_types::{
            GroupLifecycle, MarmotGroupAlert, MarmotGroupSummary, MarmotPairingStatus,
            MarmotPeerPqKeyAlert, MarmotPendingWelcomeInfo, PeerPqKeyAlertSource,
        };
        use nostrblue_protocol::messaging_types::{
            ChatFeedType, ChatNotificationMode, UnifiedChatAvatar, UnifiedChatBucket,
            UnifiedChatId,
        };

        let gid = "seed-mls-group".to_string();
        *crate::stores::social::marmot_store::ACTIVE_MLS_GROUP.write() = Some(gid.clone());
        *MARMOT_OPTED_IN.write() = true;
        MARMOT_READINESS_STATE.resolve().set(MarmotReadinessState {
            checked: true,
            enabled: true,
            has_signer: true,
            vault_initialized: true,
            ..Default::default()
        });
        MARMOT_HISTORY_NOTICES.resolve().insert_entry(
            gid.clone(),
            vec![MarmotHistoryNotice {
                mls_group_id_hex: gid.clone(),
                kind: "pagination_truncated".to_string(),
                detail: "truncated".to_string(),
                created_at: 1,
            }],
        );
        MARMOT_REJOIN_STATUS
            .resolve()
            .insert_entry(gid.clone(), MarmotGroupRejoinStatus::Pending { attempts: 1 });
        MARMOT_PUSH_GOSSIP_STATUS.resolve().insert_entry(
            gid.clone(),
            nostrblue_protocol::marmot_types::MarmotPushGossipGroupStatus {
                mls_group_id_hex: gid.clone(),
                active_peer_tokens: 1,
                own_announced: true,
                v2_supported: true,
            },
        );
        MARMOT_IMPORT_STATE.resolve().insert_entry(
            gid.clone(),
            MarmotHistoryImportState {
                in_progress_label: Some("Phone".to_string()),
                batches: Vec::new(),
            },
        );
        MARMOT_SIGN_IN_ALERTS
            .resolve()
            .set(MarmotSignInAlertsStore {
                unrecognized_sign_ins: vec![
                    nostrblue_protocol::marmot_types::MarmotUnrecognizedSignIn {
                        slot_id_hex: "aa".repeat(32),
                        client: "other".to_string(),
                        appeared_at: 1,
                        last_seen_at: 1,
                        before_this_device: false,
                        signed_in: true,
                        state: "prompt".to_string(),
                        other_pq_key: false,
                    },
                ],
                compromise_warnings: Vec::new(),
            });
        MARMOT_DEVICE_SYNC_PROGRESS
            .resolve()
            .set(MarmotDeviceSyncProgress {
                active: true,
                total_chats: 2,
                ..Default::default()
            });
        *crate::stores::social::marmot_store::MARMOT_KEY_PACKAGE_REF.write() =
            Some("seed-kp-ref".to_string());
        *MARMOT_MESSAGES_REVISION.write() = 9;
        crate::stores::social::marmot_store::MARMOT_GROUPS
            .write()
            .push(MarmotGroupSummary {
                mls_group_id_hex: gid.clone(),
                nostr_group_id_hex: "bb".repeat(32),
                past_nostr_group_ids: Vec::new(),
                name: "Seed Group".to_string(),
                description: String::new(),
                admin_pubkeys: Vec::new(),
                relays: Vec::new(),
                epoch: 1,
                members: Vec::new(),
                lifecycle: GroupLifecycle::Active,
                encrypted_media_v2: true,
                ciphersuite: 0x0020,
                is_post_quantum: true,
                retention_secs: 0,
                avatar_url: None,
                avatar_dim: None,
                avatar_thumbhash: None,
                encrypted_avatar_hash_hex: None,
                encrypted_avatar_media_type: None,
                encrypted_avatar_nonce_hex: None,
                blossom_endpoints: Vec::new(),
                can_disband: false,
                can_reinit_to_pq: false,
                is_device_group: false,
                is_removed: false,
                is_unrecoverable: false,
                pending_confirmation: false,
                welcomer_pubkey_hex: None,
                quarantined_reason: None,
                has_pending_commit: false,
                reinit_successor_group_id_hex: None,
                member_device_counts: Vec::new(),
            });
        crate::stores::social::marmot_store::MARMOT_PENDING_WELCOMES
            .write()
            .push(crate::stores::social::marmot_store::PendingMarmotWelcome::from(
                MarmotPendingWelcomeInfo {
                    welcome_id_hex: "seed-wrap".to_string(),
                    mls_group_id_hex: gid.clone(),
                    group_name: "Seed Invite".to_string(),
                    group_description: String::new(),
                    welcomer_pubkey_hex: Some("aa".repeat(32)),
                    relays: Vec::new(),
                    ciphersuite: 0x0020,
                    is_post_quantum: true,
                    requires_ratchet_tree_fetch: false,
                    ratchet_tree_urls: Vec::new(),
                    ratchet_tree_sha256_hex: None,
                    ratchet_tree_size: None,
                    is_rejoin: false,
                    created_at: 1,
                },
            ));
        *MARMOT_PAIRING_STATUS.write() = Some(MarmotPairingStatus {
            role: "new_device".to_string(),
            session_id_hex: "cc".repeat(16),
            phase: "awaiting_sas".to_string(),
            sas_emojis: Vec::new(),
            peer_key_package_event_id_hex: None,
            peer_key_package_ref_hex: None,
            peer_slot_hex: None,
            device_group_id_hex: None,
            competing_requests: false,
            ready_to_link_group: false,
            failure_reason: None,
            started_at: None,
        });
        MARMOT_PEER_PQ_ALERTS.write().push(MarmotPeerPqKeyAlert {
            account_id_hex: "aa".repeat(32),
            observed_pq_key_hash_hex: Some("dd".repeat(32)),
            pinned_pq_key_hash_hex: Some("ee".repeat(32)),
            group_id_hex: Some(gid.clone()),
            leaf_index: Some(1),
            source: PeerPqKeyAlertSource::Welcome,
            first_seen_at: 1,
        });
        MARMOT_GROUP_HAS_OLDER.resolve().insert_entry(gid.clone(), true);
        MARMOT_GROUP_ALERTS.resolve().insert_entry(
            gid.clone(),
            vec![MarmotGroupAlert {
                mls_group_id_hex: gid.clone(),
                kind: "quarantined".to_string(),
                detail: "seed".to_string(),
                reference_id_hex: None,
                created_at: 1,
            }],
        );
        MARMOT_PENDING_SENDS.resolve().insert_entry(
            gid.clone(),
            vec![MarmotPendingSend {
                id: "seed-send".to_string(),
                mls_group_id_hex: gid.clone(),
                kind: 9,
                preview: "seed".to_string(),
                state: MarmotPendingSendState::AcceptedPending,
                error: None,
                queued_intent_id_hex: Some("seed-intent".to_string()),
                created_at: 1,
            }],
        );
        crate::stores::social::marmot_store::MARMOT_MESSAGES
            .resolve()
            .insert_entry(
                gid.clone(),
                vec![nostrblue_protocol::marmot_types::DecryptedMarmotMessage {
                    event_id: "seed-event".to_string(),
                    outer_event_id: "seed-outer".to_string(),
                    mls_group_id_hex: gid.clone(),
                    nostr_group_id_hex: "seed-nostr-group".to_string(),
                    sender_pubkey_hex: "seed-sender".to_string(),
                    kind: 9,
                    tags: Vec::new(),
                    content: "seed".to_string(),
                    created_at: 1,
                    epoch: 0,
                    expires_at: None,
                    retention_seconds: 0,
                    moderation_grant: None,
                    invalidated: false,
                    origin_commit_id: None,
                    media_secret_hex: None,
                }],
            );
        let chat_id = UnifiedChatId::Marmot(gid.clone());
        UNIFIED_CHAT_INDEX.write().push(UnifiedChatIndexEntry {
            id: chat_id.clone(),
            protocol: ChatFeedType::Marmot,
            bucket: UnifiedChatBucket::Known,
            is_pinned: false,
            last_activity_ts: 1,
        });
        UNIFIED_CHAT_ROWS.resolve().insert_entry(
            chat_id.clone(),
            UnifiedChatRow {
                id: chat_id,
                room_key: format!("mls:{gid}"),
                protocol: ChatFeedType::Marmot,
                bucket: UnifiedChatBucket::Known,
                title: "Seed Group".to_string(),
                preview: "seed".to_string(),
                preview_sender_pubkey: None,
                avatar: UnifiedChatAvatar::SingleUser("aa".repeat(32)),
                last_activity_ts: 1,
                unread_count: 1,
                unread_mention_count: 0,
                notification_mode: ChatNotificationMode::All,
                is_pinned: false,
                is_archived: false,
                is_pending_invite: false,
                is_post_quantum: true,
                has_draft: false,
                has_pending_sends: true,
                target_route: nostrblue_core::route_paths::RoutePath::new("/marmot/seed-mls-group"),
            },
        );
    }
    fn marmot_messages_cleared() -> bool {
        use crate::stores::entity_store::EntityStoreExt;
        use nostrblue_core::lifecycle::{
            MARMOT_DEVICE_SYNC_PROGRESS, MARMOT_GROUP_ALERTS, MARMOT_GROUP_HAS_OLDER,
            MARMOT_HISTORY_NOTICES, MARMOT_IMPORT_STATE, MARMOT_MESSAGES_REVISION, MARMOT_OPTED_IN,
            MARMOT_PAIRING_STATUS, MARMOT_PEER_PQ_ALERTS, MARMOT_PENDING_SENDS,
            MARMOT_PUSH_GOSSIP_STATUS, MARMOT_READINESS_STATE, MARMOT_REJOIN_STATUS,
            MARMOT_SIGN_IN_ALERTS,
            UNIFIED_CHAT_INDEX, UNIFIED_CHAT_ROWS,
        };
        crate::stores::social::marmot_store::peek_group_messages("seed-mls-group").is_empty()
            && crate::stores::social::marmot_store::MARMOT_GROUPS.peek().is_empty()
            && crate::stores::social::marmot_store::MARMOT_PENDING_WELCOMES
                .peek()
                .is_empty()
            && crate::stores::social::marmot_store::MARMOT_KEY_PACKAGE_REF
                .peek()
                .is_none()
            && crate::stores::social::marmot_store::ACTIVE_MLS_GROUP
                .peek()
                .is_none()
            && !*MARMOT_OPTED_IN.peek()
            && !MARMOT_READINESS_STATE.peek().checked
            && !MARMOT_READINESS_STATE.peek().enabled
            && *MARMOT_MESSAGES_REVISION.peek() == 0
            && MARMOT_PAIRING_STATUS.peek().is_none()
            && MARMOT_PEER_PQ_ALERTS.peek().is_empty()
            && MARMOT_GROUP_HAS_OLDER
                .resolve()
                .snapshot_entries()
                .is_empty()
            && MARMOT_GROUP_ALERTS.resolve().snapshot_entries().is_empty()
            && MARMOT_HISTORY_NOTICES.resolve().snapshot_entries().is_empty()
            && MARMOT_IMPORT_STATE.resolve().snapshot_entries().is_empty()
            && MARMOT_REJOIN_STATUS.resolve().snapshot_entries().is_empty()
            && MARMOT_PUSH_GOSSIP_STATUS
                .resolve()
                .snapshot_entries()
                .is_empty()
            && MARMOT_SIGN_IN_ALERTS.peek().unrecognized_sign_ins.is_empty()
            && MARMOT_SIGN_IN_ALERTS.peek().compromise_warnings.is_empty()
            && !MARMOT_DEVICE_SYNC_PROGRESS.peek().active
            && MARMOT_PENDING_SENDS.resolve().snapshot_entries().is_empty()
            && UNIFIED_CHAT_INDEX.peek().is_empty()
            && UNIFIED_CHAT_ROWS.resolve().snapshot_entries().is_empty()
    }

    #[cfg(feature = "nests")]
    fn seed_nest_room() {
        crate::stores::nest_room_store::set_joined(true);
    }
    #[cfg(feature = "nests")]
    fn nest_room_cleared() -> bool {
        !crate::stores::nest_room_store::NEST_ROOM.read().is_joined
    }

    fn seed_wave10_user_caches() {
        use crate::stores::entity_store::EntityStoreExt;
        crate::stores::calendar_store::MY_RSVP_REGISTRY
            .resolve()
            .insert_entry(
                "31922:seed:ev".to_string(),
                crate::utils::nip52::CalendarRsvp {
                    event_id: "rsvp-seed".to_string(),
                    pubkey: "aa".repeat(32),
                    d_tag: "seed".to_string(),
                    coordinate: "31925:seed:seed".to_string(),
                    event_coordinate: "31922:seed:ev".to_string(),
                    event_author: None,
                    relay_hint: None,
                    event_id_ref: None,
                    status: crate::utils::nip52::RsvpStatus::Accepted,
                    free_busy: crate::utils::nip52::FreeBusy::Busy,
                    note: String::new(),
                    created_at: 1,
                },
            );
        crate::stores::calendar_store::AVAILABILITY_TEMPLATE_REGISTRY
            .resolve()
            .insert_entry(
                "31926:seed:avail".to_string(),
                crate::utils::nip52::AvailabilityTemplate {
                    d_tag: "avail".to_string(),
                    event_id: "ev-avail".to_string(),
                    pubkey: "aa".repeat(32),
                    naddr: "naddr1seed".to_string(),
                    coordinate: "31926:seed:avail".to_string(),
                    created_at: 1,
                    title: "Seed".to_string(),
                    duration_minutes: 30,
                    interval_minutes: None,
                    buffer_before: None,
                    buffer_after: None,
                    timezone: Some("UTC".to_string()),
                    min_notice_days: None,
                    max_advance_days: None,
                    amount_sats: None,
                    schedule: Vec::new(),
                },
            );
        crate::stores::calendar_store::AVAILABILITY_BLOCK_REGISTRY
            .resolve()
            .insert_entry(
                "31927:seed:blk".to_string(),
                crate::utils::nip52::AvailabilityBlock {
                    d_tag: "blk".to_string(),
                    event_id: "ev-blk".to_string(),
                    pubkey: "aa".repeat(32),
                    coordinate: "31927:seed:blk".to_string(),
                    created_at: 1,
                    start: 1000,
                    end: 2000,
                    title: Some("Busy".to_string()),
                },
            );
        crate::stores::social::community_store::USER_PENDING_REQUESTS
            .resolve()
            .insert_entry(
                "34550:seed:comm".to_string(),
                crate::stores::social::community_store::JoinRequest {
                    id: "req-1".to_string(),
                    community_a_tag: "34550:seed:comm".to_string(),
                    user_pubkey: "aa".repeat(32),
                    reason: None,
                    created_at: 1,
                    event: None,
                },
            );
        crate::stores::social::topic_store::SUBSCRIBED_TOPICS
            .write()
            .insert("rust".to_string());
        crate::stores::audio::music_library::MUSIC_LIBRARY.write().loaded = true;
        crate::stores::profiles::cache_profile(
            &"aa".repeat(32),
            &nostr::nips::nip01::Metadata::new(),
            None,
        );
        crate::stores::profiles::PROFILE_EXHAUSTED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert("bb".repeat(32), (2, universal_time::Instant::now()));
        crate::stores::dms::DM_DELIVERY_STATUS
            .resolve()
            .insert_entry(
                EventId::from_slice(&[0x42; 32]).unwrap(),
                crate::stores::dms::DmDeliveryRecord {
                    status: crate::stores::dms::DmDeliveryStatus::Sending,
                    relays: Vec::new(),
                    conversation_key: "seed-conv".to_string(),
                    content: "seed".to_string(),
                    reply_to: None,
                    subject: None,
                    expiration_secs: None,
                    rumor: None,
                    expected_recipient_wraps: 1,
                    expected_wrap_ids: std::collections::HashSet::new(),
                    expected_self_wrap_id: None,
                    recipient_wrap_outcomes: std::collections::HashMap::new(),
                    self_wrap_succeeded: None,
                    accepted_relays: Vec::new(),
                },
            );
        #[cfg(feature = "mostro")]
        mostro::ratings::upsert_rating(
            "aa".repeat(32),
            mostro_core::prelude::Rating::new(1, 5.0, 5, 5, 5),
        );
        crate::components::viewers::profile_viewer::account_reset_test_hooks::seed();
        #[cfg(feature = "scripture")]
        {
            crate::routes::faith_split::ensure_faith_chunk_initialized_for_test();
            *crate::stores::bible_store::BIBLE_STORE_INITIALIZED.write() = true;
            *crate::stores::bible_store::FAVORITE_TRANSLATIONS.write() = vec!["BSB".to_string()];
            *crate::stores::quran_store::FAVORITE_EDITIONS.write() = vec!["en.asad".to_string()];
        }
        crate::stores::stories_store::seen::SEEN_STORIES
            .write()
            .push("seed-story".to_string());
        crate::stores::social::topic_store::TOPIC_VOTES_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(
                "seed-topic-post".to_string(),
                crate::stores::social::topic_store::VoteCounts {
                    upvotes: 1,
                    downvotes: 0,
                    user_vote: Some(crate::stores::social::topic_store::VoteDirection::Up),
                },
            );
        crate::stores::ui::sync_store::SYNC_SERVICE_STATE
            .write()
            .last_error = Some("seed error".to_string());
        #[cfg(feature = "weather")]
        {
            crate::routes::weather::ensure_weather_chunk_initialized_for_test();
            nostrblue_weather::stores::location_store::LOCATIONS.write().push(
                nostrblue_weather::stores::location_store::SavedLocation {
                    id: "seed-city".to_string(),
                    name: "Seed City".to_string(),
                    lat: 1.0,
                    lon: 2.0,
                    timezone: None,
                    country: None,
                    admin1: None,
                    is_current_gps: false,
                },
            );
        }
        *crate::stores::social::pin_boards_store::USER_PINS_HYDRATED.write() = true;
        *crate::stores::directory_store::DIRECTORY_STORE_INITIALIZED.write() = true;
        crate::services::aggregation::get_counts_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                "aa".repeat(32),
                crate::services::aggregation::InteractionCounts {
                    likes: 1,
                    user_liked: Some(true),
                    ..Default::default()
                },
            );
    }

    fn wave10_user_caches_cleared() -> bool {
        use crate::stores::entity_store::EntityStoreExt;
        #[cfg(feature = "mostro")]
        let ratings_ok = mostro::ratings::RATINGS
            .resolve()
            .snapshot_entries()
            .is_empty();
        #[cfg(not(feature = "mostro"))]
        let ratings_ok = true;
        #[cfg(feature = "scripture")]
        let bible_ok = !*crate::stores::bible_store::BIBLE_STORE_INITIALIZED.peek()
            && crate::stores::bible_store::FAVORITE_TRANSLATIONS.peek().is_empty()
            && crate::stores::quran_store::FAVORITE_EDITIONS.peek().is_empty();
        #[cfg(not(feature = "scripture"))]
        let bible_ok = true;
        #[cfg(feature = "weather")]
        let weather_ok = nostrblue_weather::stores::location_store::LOCATIONS
            .peek()
            .is_empty();
        #[cfg(not(feature = "weather"))]
        let weather_ok = true;
        crate::stores::calendar_store::MY_RSVP_REGISTRY
            .resolve()
            .snapshot_entries()
            .is_empty()
            && crate::stores::calendar_store::AVAILABILITY_TEMPLATE_REGISTRY
                .resolve()
                .snapshot_entries()
                .is_empty()
            && crate::stores::calendar_store::AVAILABILITY_BLOCK_REGISTRY
                .resolve()
                .snapshot_entries()
                .is_empty()
            && crate::stores::social::community_store::USER_PENDING_REQUESTS
                .resolve()
                .snapshot_entries()
                .is_empty()
            && crate::stores::social::topic_store::SUBSCRIBED_TOPICS
                .peek()
                .is_empty()
            && !crate::stores::audio::music_library::MUSIC_LIBRARY.read().loaded
            && crate::stores::profiles::PROFILE_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
            && crate::stores::profiles::PROFILE_EXHAUSTED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
            && crate::stores::profiles::PROFILE_REGISTRY
                .resolve()
                .snapshot_entries()
                .is_empty()
            && crate::stores::dms::DM_DELIVERY_STATUS
                .resolve()
                .snapshot_entries()
                .is_empty()
            && ratings_ok
            && crate::components::viewers::profile_viewer::account_reset_test_hooks::is_cleared()
            && bible_ok
            && weather_ok
            && crate::stores::stories_store::seen::SEEN_STORIES.peek().is_empty()
            && crate::stores::social::topic_store::TOPIC_VOTES_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
            && crate::stores::ui::sync_store::SYNC_SERVICE_STATE
                .peek()
                .last_error
                .is_none()
            && !*crate::stores::social::pin_boards_store::USER_PINS_HYDRATED.peek()
            && !*crate::stores::directory_store::DIRECTORY_STORE_INITIALIZED.peek()
            && crate::services::aggregation::get_counts_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cache
                .is_empty()
    }

    fn seed_wave4_caches() {
        use crate::stores::entity_store::EntityStoreExt;
        use nostr::event::FinalizeEvent;
        let keys = nostr::key::Keys::generate();
        let eid = EventId::from_slice(&[0x55; 32]).unwrap();
        let pk = keys.public_key();
        let addr_ev = nostr::event::EventBuilder::new(nostr::event::Kind::LongFormTextNote, "seed")
            .tag(nostr::event::Tag::identifier("seed"))
            .finalize(&keys)
            .unwrap();
        crate::stores::event_cache::ADDRESSABLES.resolve().insert_entry(
            crate::stores::event_cache::CoordinateKey::new(30023, pk, "seed"),
            std::rc::Rc::new(crate::stores::event_cache::NoteEntity::new(addr_ev)),
        );
        crate::stores::event_cache::DELETED_EVENTS
            .resolve()
            .insert_entry(eid, std::collections::HashSet::from([pk]));
        crate::stores::event_cache::DELETED_COORDINATES
            .resolve()
            .insert_entry(
                crate::stores::event_cache::CoordinateKey::new(30023, pk, "seed"),
                1_700_000_000,
            );
        crate::stores::event_cache::VANISHED_AUTHORS
            .resolve()
            .insert_entry(pk, 1_700_000_000);
        *crate::stores::relay::coverage::FOLLOW_OUTBOX_PLAN.write() =
            crate::stores::relay::coverage::FollowOutboxPlan {
                relay_authors: vec![(
                    nostr::types::url::RelayUrl::parse("wss://seed.example").unwrap(),
                    vec![pk],
                )],
                uncovered_authors: vec![pk],
                version: 1,
            };
        *crate::stores::dms::DM_OLDEST_WRAP_TS.write() = Some(1_700_000_000);
        *crate::stores::dms::DM_HAS_MORE_HISTORY.write() = true;
        let note = nostr::event::EventBuilder::new(nostr::event::Kind::TextNote, "spam seed")
            .finalize(&keys)
            .unwrap();
        crate::stores::social::content_policy::seed_session_spam_window_for_test(&note);
        crate::services::admission_policy::record_relay_purpose(
            "wss://seed-purpose.example",
            crate::services::admission_policy::AuthRelayPurpose::Outbox,
        );
        crate::hooks::use_viewport_engagement::ENGAGED_IDS
            .write()
            .insert("ee".repeat(32));
        crate::stores::subscription_coordinator::POLL_VOTES_REGISTRY
            .resolve()
            .insert_entry(eid, vec![note.clone()]);
        crate::stores::subscription_coordinator::POLL_VOTES_LOADED
            .resolve()
            .insert_entry(eid, true);
    }

    fn wave4_caches_cleared() -> bool {
        use crate::stores::entity_store::EntityStoreExt;
        crate::stores::event_cache::ADDRESSABLES
            .resolve()
            .snapshot_entries()
            .is_empty()
            && crate::stores::event_cache::DELETED_EVENTS
                .resolve()
                .snapshot_entries()
                .is_empty()
            && crate::stores::event_cache::DELETED_COORDINATES
                .resolve()
                .snapshot_entries()
                .is_empty()
            && crate::stores::event_cache::VANISHED_AUTHORS
                .resolve()
                .snapshot_entries()
                .is_empty()
            && crate::stores::relay::coverage::FOLLOW_OUTBOX_PLAN
                .peek()
                .relay_authors
                .is_empty()
            && crate::stores::relay::coverage::FOLLOW_OUTBOX_PLAN
                .peek()
                .uncovered_authors
                .is_empty()
            && crate::stores::dms::DM_OLDEST_WRAP_TS.peek().is_none()
            && !*crate::stores::dms::DM_HAS_MORE_HISTORY.peek()
            && crate::stores::social::content_policy::session_spam_window_is_empty_for_test()
            && crate::services::admission_policy::relay_purpose("wss://seed-purpose.example")
                == crate::services::admission_policy::AuthRelayPurpose::Unknown
            && crate::hooks::use_viewport_engagement::ENGAGED_IDS
                .peek()
                .is_empty()
            && crate::stores::subscription_coordinator::POLL_VOTES_REGISTRY
                .resolve()
                .snapshot_entries()
                .is_empty()
            && crate::stores::subscription_coordinator::POLL_VOTES_LOADED
                .resolve()
                .snapshot_entries()
                .is_empty()
    }

    fn seed_password_prompt() {
        crate::stores::auth_store::PASSWORD_PROMPT.write().loading = true;
        crate::stores::auth_store::PASSWORD_PROMPT.write().ncryptsec = Some("ncryptsec1seed".to_string());
    }
    fn password_prompt_cleared() -> bool {
        let prompt = crate::stores::auth_store::PASSWORD_PROMPT.peek();
        !prompt.loading
            && !prompt.required
            && prompt.ncryptsec.is_none()
            && prompt.error.is_none()
    }

    fn seed_scheduled_and_switcher_state() {
        *crate::stores::content::scheduled_posts::SCHEDULED_POSTS_VERSION.write() = 7;
        *crate::stores::ui::back_navigation::ACCOUNT_SWITCHER_OPEN.write() = true;
    }
    fn scheduled_and_switcher_state_cleared() -> bool {
        *crate::stores::content::scheduled_posts::SCHEDULED_POSTS_VERSION.peek() == 0
            && !*crate::stores::ui::back_navigation::ACCOUNT_SWITCHER_OPEN.peek()
    }

    fn seed_incoming_share_state() {
        *crate::stores::ui::incoming_share::PENDING_INCOMING_SHARE.write() = Some(
            crate::stores::ui::incoming_share::IncomingSharePayload::from_query_params(
                Some("Seed title".to_string()),
                Some("Seed body".to_string()),
                None,
            ),
        );
        *crate::stores::ui::incoming_share::PENDING_SHARE_SEED.write() =
            Some(crate::stores::ui::incoming_share::ShareComposerSeed::Note {
                text: "seed".to_string(),
                files: Vec::new(),
            });
    }
    fn incoming_share_state_cleared() -> bool {
        crate::stores::ui::incoming_share::PENDING_INCOMING_SHARE
            .peek()
            .is_none()
            && crate::stores::ui::incoming_share::PENDING_SHARE_SEED
                .peek()
                .is_none()
    }

    fn seed_session_aux_stores() {
        use crate::stores::media::gif_store::{
            GifMetadata, GifResultsStoreStoreExt, RecentGifsStoreStoreExt,
        };
        crate::stores::ui::search_history::seed_memory_for_test("secret query");
        crate::stores::ui::mention_mru::seed_memory_for_test(&"aa".repeat(32));
        let gif = GifMetadata {
            url: "https://example.test/seed.gif".to_string(),
            thumbnail: None,
            dimensions: None,
            size: None,
            blurhash: None,
            alt: None,
            summary: None,
            description: None,
            created_at: nostr::types::Timestamp::from(1),
        };
        crate::stores::media::gif_store::GIF_RESULTS
            .resolve()
            .data()
            .write()
            .push(gif.clone());
        crate::stores::media::gif_store::RECENT_GIFS
            .resolve()
            .data()
            .write()
            .push(gif);
        *crate::stores::media::gif_store::GIF_LOADING.write() = true;
        *crate::stores::media::gif_store::GIF_OLDEST_TIMESTAMP.write() =
            Some(nostr::types::Timestamp::from(1));
        *crate::stores::media::gif_store::CURRENT_SEARCH_QUERY.write() = "cats".to_string();
        *crate::stores::media::gif_store::GIF_SEARCH_SEQ.write() = 9;
        #[cfg(feature = "chess")]
        {
            crate::stores::chess::lobby_state::CHESS_LOBBY.write().is_loading = true;
            crate::stores::chess::lobby_state::CHESS_LOBBY.write().error =
                Some("seed error".to_string());
        }
        #[cfg(feature = "places")]
        {
            *nostrblue_events_places::stores::deflock_store::VIEWPORT.write() =
                Some(nostrblue_protocol::places::Point { lat: 37.7, lon: -122.4 });
            nostrblue_events_places::stores::deflock_store::FILTERS
                .write()
                .search_query = "flock".to_string();
            *nostrblue_events_places::stores::places_store::VIEWPORT.write() =
                Some((37.7, -122.4, 12.0));
        }
    }

    fn session_aux_stores_cleared() -> bool {
        use crate::stores::media::gif_store::{GifResultsStoreStoreExt, RecentGifsStoreStoreExt};
        #[cfg(feature = "chess")]
        let chess_ok = *crate::stores::chess::lobby_state::CHESS_LOBBY.peek()
            == crate::stores::chess::lobby_state::ChessLobbyState::default();
        #[cfg(not(feature = "chess"))]
        let chess_ok = true;
        #[cfg(feature = "places")]
        let places_ok = nostrblue_events_places::stores::deflock_store::VIEWPORT
            .peek()
            .is_none()
            && *nostrblue_events_places::stores::deflock_store::FILTERS.peek()
                == nostrblue_events_places::stores::deflock_store::CameraFilters::default()
            && nostrblue_events_places::stores::places_store::VIEWPORT
                .peek()
                .is_none();
        #[cfg(not(feature = "places"))]
        let places_ok = true;
        crate::stores::ui::search_history::is_memory_empty_for_test()
            && crate::stores::ui::mention_mru::is_memory_empty_for_test()
            && crate::stores::media::gif_store::GIF_RESULTS
                .resolve()
                .data()
                .peek()
                .is_empty()
            && crate::stores::media::gif_store::RECENT_GIFS
                .resolve()
                .data()
                .peek()
                .is_empty()
            && !*crate::stores::media::gif_store::GIF_LOADING.peek()
            && crate::stores::media::gif_store::GIF_OLDEST_TIMESTAMP
                .peek()
                .is_none()
            && crate::stores::media::gif_store::CURRENT_SEARCH_QUERY
                .peek()
                .is_empty()
            && *crate::stores::media::gif_store::GIF_SEARCH_SEQ.peek() == 0
            && chess_ok
            && places_ok
    }

    #[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
    fn seed_google_backup_state() {
        *crate::stores::auth_store::GOOGLE_BACKUP_STATE.write() =
            crate::services::cloud_backup::GoogleBackupState::SigningIn;
    }
    #[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
    fn google_backup_state_cleared() -> bool {
        *crate::stores::auth_store::GOOGLE_BACKUP_STATE.peek()
            == crate::services::cloud_backup::GoogleBackupState::Idle
    }

    #[test]
    fn registry_resets_every_listed_signal() {
        // `clear_edit_cache` and `clear_profiles` empty process-wide caches
        // that other unit tests read/write: serialize with them.
        let _edits = EDIT_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _profiles = crate::stores::profiles::PROFILE_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _sub_assembler = crate::stores::sub_assembler::SUB_ASSEMBLER_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _lnurl = crate::services::payments::lnurl::LNURL_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _dms = crate::stores::social::dms::DM_STORE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // GlobalSignal and `Store` access need a Dioxus runtime and a current
        // scope. The dom must outlive the guard: it owns the runtime.
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus::core::ScopeId::ROOT, || {
            #[cfg(feature = "marketplace")]
            crate::routes::shop_split::ensure_shop_chunk_initialized_for_test();
            #[cfg(feature = "code_hosting")]
            crate::routes::code_split::ensure_code_chunk_initialized_for_test();
            #[cfg(feature = "ai_chat")]
            crate::routes::ai_chat_split::ensure_ai_chat_chunk_initialized_for_test();
            crate::routes::video_live_split::ensure_video_live_chunk_initialized_for_test();
            crate::routes::social_spaces_split::ensure_social_spaces_chunk_initialized_for_test();
            crate::routes::knowledge_base_split::ensure_kb_chunk_initialized_for_test();
            crate::routes::audio_split::ensure_audio_chunk_initialized_for_test();
            crate::routes::events_places_split::ensure_events_places_chunk_initialized_for_test();
            crate::routes::extras_split::ensure_extras_chunk_initialized_for_test();
            #[cfg(feature = "mostro")]
            crate::routes::mostro_split::ensure_mostro_chunk_initialized_for_test();
            // Intentionally do NOT initialize `wallets_split`: wallet store
            // resets must run unconditionally even when `/wallet` UI never mounted.
            for (name, seed, cleared) in listed() {
                seed();
                assert!(
                    !cleared(),
                    "{name}: the seed did not register, so the reset check would be vacuous"
                );
            }

            let mute_block_generation = *nostr_client::MUTE_BLOCK_INVALIDATE.peek();

            reset_account_signals();

            // The mute/block cache generation is bumped, not reset to a
            // logged-out value, so it has no `LISTED` entry: assert the bump
            // directly — it is what makes every mounted cache refetch.
            assert_ne!(
                *nostr_client::MUTE_BLOCK_INVALIDATE.peek(),
                mute_block_generation,
                "the mute/block cache generation must be bumped on logout"
            );

            for (name, _, cleared) in listed() {
                assert!(cleared(), "{name} survived the account reset");
            }
        });
    }

    #[test]
    fn preserve_staged_share_guard_keeps_share_across_reset() {
        let _edits = EDIT_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _profiles = crate::stores::profiles::PROFILE_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _sub_assembler = crate::stores::sub_assembler::SUB_ASSEMBLER_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _lnurl = crate::services::payments::lnurl::LNURL_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _dms = crate::stores::social::dms::DM_STORE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus::core::ScopeId::ROOT, || {
            seed_incoming_share_state();
            {
                let _preserve = crate::stores::auth_store::PreserveStagedShareGuard::acquire();
                assert!(crate::stores::auth_store::should_preserve_staged_share_on_reset());
                reset_account_signals();
                assert!(
                    !incoming_share_state_cleared(),
                    "staged incoming share must survive reset while PreserveStagedShareGuard is held"
                );
            }
            assert!(!crate::stores::auth_store::should_preserve_staged_share_on_reset());
            reset_account_signals();
            assert!(
                incoming_share_state_cleared(),
                "staged incoming share must clear normally once guard drops"
            );
        });
    }
}
