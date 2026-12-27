use super::*;
use crate::stores::nostr_client;
use dioxus::signals::ReadableExt;
use nostr::key::PublicKey;

/// Run post-login initialization steps (notifications, subscriptions, emoji fetch)
/// This should be called after any successful login or session restoration
///
/// Every step is followed by a session-generation check: if a logout or a
/// newer login superseded this pipeline, the task exits instead of letting
/// a stale pipeline write auth-scoped state (relay lists, preference blobs,
/// Mostro settings) under the new session.
pub(super) fn run_post_login_init() {
    use std::sync::atomic::Ordering;
    // Each call is a new generation: the most recent login wins, and every
    // older pipeline that is still running sees itself superseded.
    let generation = SESSION_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    // From this moment the preference blobs count as loading, so a route
    // that deep-links in during boot waits for them instead of answering
    // from an older source (`user_prefs::migration`).
    crate::stores::user_prefs::migration::mark_load_scheduled();
    crate::stores::onboarding::init_for_active_account();
    dioxus_core::spawn_forever(async move {
        log::info!("Running post-login initialization...");
        // Settles the preference-load states if this pipeline ends before
        // it reaches them.
        let _settle_preference_loads =
            crate::stores::user_prefs::migration::SettleOnExit::new(generation);
        crate::stores::notifications::load_checked_at();

        let Some(pubkey_str) = get_pubkey() else { return; };
        let Ok(pk) = PublicKey::from_hex(&pubkey_str) else { return; };

        // Bail out (with a log) as soon as the session this pipeline
        // belongs to is no longer the current one.
        macro_rules! superseded {
            () => {
                if !session_current(generation) {
                    log::info!("post-login init superseded");
                    return;
                }
            };
        }

        // Track A (profile warming — Phase 1: DB-only, instant paint):
        // `warmup_profiles_from_db` reads contacts + metadata from the SDK
        // local database without touching the network. It provides instant
        // profile data for any follows already cached from prior sessions.
        // `spawn_forever` pins the task to `ScopeId::ROOT` so it isn't
        // cancelled when the outer scope ends.
        dioxus_core::spawn_forever(async move {
            warmup_profiles_from_db(pk).await;
        });

        // RELAY SETUP (sequential — eliminates the race that existed when this
        // was a fire-and-forget spawn_forever in set_signer racing with a
        // wait_for_user_relays poll). Everything here must complete before the
        // NIP-78 loaders run.
        let client = match crate::stores::nostr_client::get_client() {
            Some(c) => c,
            None => {
                log::error!("run_post_login_init: no client, aborting");
                return;
            }
        };
        crate::stores::relay::apply_local_relays_to_client(client.clone()).await;
        superseded!();

        // SEED relay lists from disk (localStorage mirror + SDK DB) BEFORE the
        // first connect(). This eliminates the USER_RELAYS_APPLIED race (the
        // architectural root cause of issue #351): the user's relays are in the
        // pool and the gate can flip synchronously, rather than after a network
        // round-trip. The mirror is the durable tier (survives the SDK DB's 50k
        // eviction cap); the DB is supplemental.
        //
        // NIP-51 private lists are NOT decrypted here — decryption needs the
        // signer and runs later in `init_own_relay_lists` (below), after the
        // readiness gates. Their decrypted mirrors DO seed here (written by
        // prior sessions), so indexers get the user's list in connect wave 1.
        let seeded =
            crate::stores::relay::persistence::collect_relay_lists_from_disk(&client, pk).await;
        crate::stores::relay::persistence::apply_seeded_relays_to_pool(client.clone(), &seeded)
            .await;
        superseded!();

        // Add indexer relays as early as possible — before the first connect()
        // — so they connect in the FIRST wave (in parallel with the default
        // relays) rather than after the NIP-65 round-trip. `pool.connect()`
        // connects every pool member regardless of flags, and indexers are
        // DISCOVERY-only so they stay invisible to broadcast subscriptions.
        // This makes metadata fetches (`fetch_events_from_indexers`) usable
        // within ~1-3s on a cold start instead of after the NIP-65 fetch, and
        // widens the relay set the connect-poll below can succeed on.
        crate::stores::relay::nip65::add_indexer_relays_to_client(client.clone()).await;
        superseded!();

        // Write seeded relay lists to signals synchronously (no awaits between
        // writes — Dioxus WritableRef must not be held across a yield point).
        let user_metadata_seeded =
            crate::stores::relay::persistence::write_seeded_relay_lists_to_signals(&seeded);

        // Connect and poll for at least one connected relay before fetching
        // NIP-65. On WASM, WebSocket TLS handshakes can take 3-5s on a cold
        // start. This poll loop keeps checking every 200ms for up to 15s.
        // (Also connects the indexer relays added above.)
        client.connect().await;
        superseded!();
        let connect_start = universal_time::Instant::now();
        if crate::stores::relay::connection::wait_for_any_relay_connected(
            &client,
            std::time::Duration::from_secs(15),
        )
        .await
        {
            log::info!(
                "Relay connected after {}ms, proceeding with NIP-65 fetch",
                connect_start.elapsed().as_millis()
            );
        } else {
            log::warn!("No relays connected after 15s, proceeding anyway");
        }
        superseded!();

        // Flip the readiness gate synchronously when the disk seed provided the
        // user's relay list. This unblocks every `wait_for_user_relays` caller
        // (44 sites) and `USER_RELAYS_APPLIED` reader (11 sites) immediately,
        // rather than after the NIP-65 network fetch below. The network fetch
        // still runs as a refresh (last-write-wins via the existing
        // reconciliation in fetch_own_lists_from_indexers).
        if user_metadata_seeded && !*crate::stores::relay::USER_RELAYS_APPLIED.peek() {
            // The seeded relays joined the pool before the first connect()
            // (wave 1), but the "any relay connected" poll above may have
            // been satisfied by a DEFAULT relay. Hold the flip until a
            // quorum of the user's own READ relays is live: one-shot
            // `fetch_events_from` snapshots silently skip not-yet-connected
            // pool members, so flipping on a single relay yields sparse
            // first loads (proceed anyway after the 5s bound).
            let connected = crate::stores::relay::wait_for_user_read_relays_quorum(
                &client,
                std::time::Duration::from_secs(5),
                crate::stores::relay::USER_READ_RELAY_QUORUM_FRACTION,
                "post_login_init/early-flip",
            )
            .await;
            superseded!();
            *crate::stores::relay::USER_RELAYS_APPLIED.write() = true;
            crate::stores::nostr_client::notify_readiness_gates();
            log::info!(
                "User relays seeded from disk — USER_RELAYS_APPLIED flipped early ({} user read relays connected)",
                connected
            );
        }

        // Fetch the user's NIP-65 relay list from connected relays.
        // This is now a NETWORK REFRESH — the disk seed already populated the
        // pool and signals. It overwrites via last-write-wins reconciliation.
        // Mirror the result only on success: on Err the signals may hold
        // boot-seeded or default data that must not durably overwrite the
        // tier-1 localStorage mirror (which wins the next boot's seed).
        match crate::stores::relay::init_user_relay_lists(client.clone()).await {
            Ok(()) => {
                crate::stores::relay::persistence::persist_public_relay_lists();
            }
            Err(e) => {
                log::warn!("Failed to load user relay lists (skipping mirror persist): {}", e);
            }
        }
        superseded!();

        // Connect the user's NIP-65 relays that were just added.
        client.connect().await;
        superseded!();

        if !*crate::stores::relay::USER_RELAYS_APPLIED.peek() {
            // connect() is non-blocking: the NIP-65 relays above are in the
            // pool but still handshaking. Flipping immediately would let
            // gated fetches run against the DEFAULT relays only (targeted
            // streams silently skip not-yet-connected pool members),
            // yielding empty feeds on cold first logins. Hold until a quorum
            // of user READ relays is live (bounded; proceeds anyway on
            // timeout).
            let connected = crate::stores::relay::wait_for_user_read_relays_quorum(
                &client,
                std::time::Duration::from_secs(5),
                crate::stores::relay::USER_READ_RELAY_QUORUM_FRACTION,
                "post_login_init/late-flip",
            )
            .await;
            superseded!();
            *crate::stores::relay::USER_RELAYS_APPLIED.write() = true;
            crate::stores::nostr_client::notify_readiness_gates();
            log::info!(
                "User relays applied and connected ({} user read relays live), feed fetching unblocked",
                connected
            );
        }

        // Track A (profile warming — Phase 2+3: network backfill). Now that
        // the user's NIP-65 relays are in the pool, `fetch_contacts` can
        // actually reach the user's kind 3 and `fetch_profiles_batch_native`
        // can batch-fetch all follows' metadata from the indexers. This MUST
        // run after `USER_RELAYS_APPLIED` — previously it raced relay setup
        // and silently returned empty when the kind 3 wasn't on the default
        // relays, causing follow metadata to never load.
        {
            let pubkey_str_clone = pubkey_str.clone();
            dioxus_core::spawn_forever(async move {
                warmup_profiles_from_network(&pubkey_str_clone, generation).await;
            });
        }

        // PREFERENCE LOADS — run immediately after `USER_RELAYS_APPLIED`
        // flips (above). Their only precondition is the user's NIP-65
        // relays being in the pool + connected; the NIP-51 chain below
        // (favorite/outbox/blocked lists, custom indexers) is NOT needed
        // by any of them, and previously serialized ~60s of relay-list
        // fetching ahead of prefs loading (sidebar/settings visibly late
        // on mobile). `load_preferences` self-gates via
        // `wait_for_user_relays` and decides which sources to read: the
        // unified blobs first, then only the legacy d-tags a blob did not
        // supply.
        // Radio favorites are loaded lazily on /radio and RadioViewer once
        // `HAS_SIGNER` is ready (keeps the GOSSIP-only radio relay idle for
        // non-radio sessions).
        futures::join!(
            async {
                if let Err(e) = crate::stores::blossom_store::fetch_user_servers().await {
                    log::warn!("Failed to fetch Blossom servers: {}", e);
                }
            },
            // The Cashu auto-load follows the preferences: it reads
            // `cashu_wallet_auto_load` and the resolved terms acceptance.
            async {
                crate::stores::user_prefs::migration::load_preferences().await;
                if !session_current(generation) {
                    return;
                }
                #[cfg(feature = "cashu")]
                {
                    let settings = crate::stores::settings_store::SETTINGS.read().clone();
                    if settings.cashu_wallet_auto_load {
                        match crate::stores::cashu::check_terms_accepted().await {
                            Ok(true) => {
                                if !session_current(generation) {
                                    return;
                                }
                                log::info!("Auto-loading Cashu wallet...");
                                if let Err(e) = crate::stores::cashu::init_wallet().await {
                                    log::warn!("Failed to auto-load Cashu wallet: {}", e);
                                }
                            }
                            Ok(false) => {
                                log::debug!("Cashu terms not yet accepted, skipping auto-load");
                            }
                            Err(e) => {
                                log::warn!("Failed to check Cashu terms: {}", e);
                            }
                        }
                    }
                }
                #[cfg(not(feature = "cashu"))]
                {
                    // Cashu feature disabled at compile time; nothing to do.
                }
                #[cfg(feature = "scruple")]
                {
                    if !session_current(generation) {
                        return;
                    }
                    use crate::stores::scruple::ScrupleWalletStoreStoreExt;
                    let auto_load = crate::stores::scruple::SCRUPLE_WALLET
                        .resolve()
                        .prefs()
                        .peek()
                        .auto_load;
                    if auto_load && crate::stores::scruple::check_terms_accepted() {
                        log::info!("Auto-loading opted-in Scruple wallet...");
                        if let Err(e) = crate::stores::scruple::init_wallet().await {
                            log::warn!("Failed to auto-load Scruple wallet: {e}");
                        }
                    }
                }
                #[cfg(feature = "bch")]
                {
                    if !session_current(generation) {
                        return;
                    }
                    use crate::stores::bch::BchWalletStoreStoreExt;
                    let auto_load = crate::stores::bch::BCH_WALLET
                        .resolve()
                        .prefs()
                        .peek()
                        .auto_load;
                    if auto_load && crate::stores::bch::check_terms_accepted() {
                        log::info!("Auto-loading opted-in Bitcoin Cash wallet...");
                        if let Err(e) = crate::stores::bch::init_wallet().await {
                            log::warn!("Failed to auto-load Bitcoin Cash wallet: {e}");
                        }
                    }
                }
                #[cfg(feature = "spark")]
                {
                    if !session_current(generation) {
                        return;
                    }
                    use crate::stores::spark::SparkWalletStoreStoreExt;
                    let auto_load = crate::stores::spark::SPARK_WALLET
                        .resolve()
                        .prefs()
                        .peek()
                        .auto_load;
                    let spark_rail_enabled = {
                        let settings = crate::stores::settings_store::SETTINGS.peek().clone();
                        settings.payments.enabled
                            && settings
                                .payments
                                .enabled_rails
                                .iter()
                                .any(|r| r == nostrblue_protocol::wallet_keys::rail_ids::SPARK)
                    };
                    if (auto_load || spark_rail_enabled)
                        && crate::stores::spark::has_active_spark_key()
                        && crate::stores::spark::has_effective_api_key()
                        && crate::stores::spark::check_terms_accepted()
                    {
                        log::info!("Auto-loading Spark Bitcoin Lightning wallet...");
                        if let Err(e) = crate::stores::spark::init_wallet().await {
                            log::warn!("Failed to auto-load Spark wallet: {e}");
                        }
                    }
                }
            },
        );
        superseded!();

        // Post-relay-setup init (was previously in set_signer's spawn_forever).
        // Unified NIP-51 relay-list load: one REQ for kinds
        // 10006/10007/10012/10013/10086/10087/10088/10089 against the user's
        // relays, merging public `relay` tags with the NIP-44-encrypted
        // `.content` (community codec; replaces the old public-tags-only
        // pass and the gift-wrap query that could never reach the NIP-17
        // inbox relays). On error the disk-seeded values are kept.
        if let Err(e) = crate::stores::relay::init_own_relay_lists(client.clone()).await {
            log::warn!("Failed to load own NIP-51 relay lists (keeping seeded values): {}", e);
            crate::stores::relay::persistence::persist_public_relay_lists();
        }
        superseded!();
        // Make the user's kind 10086 indexer list authoritative in the pool
        // (adds custom indexers, removes stale defaults — see
        // `reconcile_indexer_pool`).
        crate::stores::relay::nip65::reconcile_indexer_pool(client.clone()).await;
        superseded!();
        crate::stores::relay::pool::remove_blocked_relays_from_pool(&client).await;
        superseded!();
        crate::stores::relay::nip65::fetch_own_lists_from_indexers(client.clone()).await;
        superseded!();

        // Hydrate encrypted `kind:10026` subscribed `kind:30029` Mute Sets
        // (including `10013` Private Outbox) so subscribed hidden-word filters
        // are active immediately on startup without visiting `/lists`.
        crate::platform::spawn::spawn_forever_catch_unwind(
            "hydrate_subscribed_mute_sets",
            async move {
                if !session_current(generation) {
                    return;
                }
                if let Err(e) =
                    crate::stores::social::lists_store::hydrate_subscribed_mute_sets_for_active_user()
                        .await
                {
                    log::debug!("Subscribed mute-set bootstrap skipped: {e}");
                }
            },
        );

        crate::stores::notifications::start_realtime_subscription().await;
        superseded!();
        // Restore NWC wallet connection after password unlock / Google restore /
        // account switch if not already connected during boot.
        if !crate::stores::nwc_store::is_connected() {
            crate::platform::spawn::spawn_forever_catch_unwind("nwc_post_login_restore", async move {
                if session_current(generation) {
                    crate::stores::nwc_store::restore_connection().await;
                }
            });
        }
        crate::stores::relay::start_relay_list_subscription().await;
        superseded!();
        crate::stores::emoji_store::init_emoji_fetch();
        dioxus_core::spawn_forever(async move {
            if let Err(e) = crate::stores::pinned_notes::init_pinned_notes().await {
                log::warn!("Failed to load user pinned notes: {}", e);
            }
        });
        #[cfg(feature = "mostro")]
        {
            crate::stores::mostro::client::start_background_trade_monitor().await;
            superseded!();
            // E6 invariant: `mostro::init_node_config_from_cache()` and
            // `mostro::init()` both run synchronously in `main.rs`
            // (well before this function), so the monitor can rely on
            // `try_get_node_config()` returning Some on the first poll.
            // The monitor's `dispute_status_filter` and
            // `build_trade_key_map` both depend on this.
            dioxus_core::spawn_forever(async move {
                crate::stores::mostro::cleanup::run_all_cleanup_loops().await;
            });

            // B2: hydrate persisted Mostro notifications & O(1) chat unread
            // counters from local encrypted cache on app boot, then refresh
            // legacy notifications in the background (live sync now rides `MostroPrefsBlob`).
            crate::stores::mostro::notification_store::init_from_cache();
            crate::stores::mostro::chat_read_state::hydrate_unread_counts();
            dioxus_core::spawn_forever(async move {
                let _ = crate::stores::mostro::notification_store::refresh_from_relays().await;
            });
            superseded!();
        }

        // Live cross-device sync for the unified preference blobs, now that
        // the initial load has completed. Restart (stop → start) rather than
        // rely on the "already running" guards: a re-login over a live
        // session leaves the previous subscription bound to the client that
        // `set_signer` just replaced. `stop_subscriptions` is idempotent.
        crate::stores::user_prefs::sidecar::stop_subscriptions().await;
        superseded!();
        crate::stores::user_prefs::sidecar::start_subscriptions().await;
        // List changes made offline were applied to a local copy; now that
        // the relays are reachable, check they survived (see
        // `replaceable_publish`).
        crate::platform::spawn::spawn_forever_catch_unwind("rebase_reconcile", async move {
            // Inside the task: a superseded session just ends the task.
            if !session_current(generation) {
                return;
            }
            let conflicts = crate::stores::replaceable_publish::reconcile_rebased_mutations().await;
            if !conflicts.is_empty() {
                crate::stores::publish_queue::push_notice(
                    crate::stores::publish_queue::PublishNotice::Rebased { count: conflicts.len() },
                );
            }
        });
    });
}

/// Phase 1: stream DB-warm profiles into PROFILE_CACHE. `contacts()` issues
/// a kind 3 DB query plus a kind 0 DB query for the contact pubkeys and
/// returns a `BTreeSet<Profile>` (pubkey + metadata) without touching the
/// network. We insert each as the iterator yields so early NoteCards can
/// react before the full set has been iterated.
///
/// This runs early (spawned from the top of `run_post_login_init`, before
/// relay setup) because `client.database().contacts()` is a LOCAL-only
/// operation (SDK `NostrDatabaseExt::contacts` — never touches relays).
/// It provides instant paint for any profiles already in the SDK database
/// from prior sessions or prior subscriptions.
async fn warmup_profiles_from_db(pk: PublicKey) {
    let Some(client) = nostr_client::get_client() else {
        return;
    };
    // Always warm the signed-in user's own Kind-0 first so the sidebar,
    // mobile drawer, and account switcher render their name & avatar on frame 0
    // even when their contact list is empty or not yet synced.
    let _ = crate::stores::profiles::warm_profile_from_db(pk).await;

    // Phase 1 attribution: SQLite contacts+metadata query and the insert
    // loop (JSON → Profile conversion per entry) run on the main thread.
    let _span = crate::platform::perf::begin("profile_bulk");
    match crate::utils::sdk_compat::db_contact_profiles(&client, pk).await {
        Ok(db_contacts) => {
            let count = db_contacts.len();
            if count > 0 {
                let inserted =
                    crate::stores::profiles::insert_db_warmed_profiles(&db_contacts);
                if inserted > 0 {
                    log::info!(
                        "Loaded {inserted}/{count} followed profiles into PROFILE_CACHE & PROFILE_REGISTRY from SDK database"
                    );
                }
                // Pre-populate CONTACTS_CACHE so is_following is instant on
                // the first profile view. Without this, the first
                // fetch_contacts for the current user blocks up to 5s.
                let contact_pubkeys: Vec<String> = db_contacts
                    .iter()
                    .map(|(contact_pk, _, _)| contact_pk.to_hex())
                    .collect();
                nostr_client::warm_contacts_cache(&pk.to_hex(), contact_pubkeys);
            }
        }
        Err(e) => {
            log::warn!("Failed to load contacts from SDK database: {}", e);
        }
    }
}

/// Phase 2+3: network backfill for follow metadata. MUST be called after
/// `USER_RELAYS_APPLIED` is true — otherwise `fetch_contacts` targets only
/// the default relays (which rarely have the user's kind 3), returns empty,
/// and the entire metadata warmup is skipped.
///
/// A single `fetch_contacts` (OnceCell-deduped with any concurrent caller)
/// feeds the batched `fetch_profiles_batch_native` for the missing authors.
/// `fetch_profiles_batch_native` internally re-checks the cache and the local
/// DB before issuing the relay REQ, so profiles already loaded by Phase 1
/// are skipped.
async fn warmup_profiles_from_network(pubkey_str: &str, generation: u64) {
    if !session_current(generation) {
        return;
    }
    // Defense-in-depth: ensure user relays are applied before fetching
    // contacts. `run_post_login_init` calls this AFTER setting
    // `USER_RELAYS_APPLIED`, but the gate is cheap and protects against
    // future refactor regressions.
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(10),
        "warmup_profiles_from_network",
    )
    .await;
    if !session_current(generation) {
        return;
    }

    let mut pubkeys_to_warm: std::collections::HashSet<PublicKey> =
        match nostr_client::fetch_contacts(pubkey_str.to_string()).await {
            Ok(p) => p
                .into_iter()
                .filter_map(|pk| PublicKey::from_hex(&pk).ok())
                .collect(),
            Err(e) => {
                log::warn!("Contacts fetch unavailable during profile warmup: {e}");
                std::collections::HashSet::new()
            }
        };
    if !session_current(generation) {
        return;
    }
    // Always include the signed-in user and any saved roster accounts so the
    // account switcher & sidebar never wait for a profile visit to resolve Kind-0.
    let self_pk = PublicKey::from_hex(pubkey_str).ok();
    if let Some(pk) = self_pk {
        pubkeys_to_warm.insert(pk);
    }
    for acct in crate::stores::account_roster::load_roster() {
        if let Ok(pk) = PublicKey::from_hex(&acct.pubkey_hex) {
            pubkeys_to_warm.insert(pk);
        }
    }
    if pubkeys_to_warm.is_empty() {
        return;
    }
    // Wait for an indexer to actually connect before fetching. The indexers
    // are added at boot and connect via `pool.connect()` (boot + login), but on
    // a cold WASM start the TLS handshakes take 3-5s each. Fetching before any
    // indexer is connected yields nothing (and `fetch_events_from_indexers`
    // returns Err so those pubkeys stay retryable instead of being exhausted).
    if let Some(client) = nostr_client::get_client() {
        crate::stores::relay::nip65::wait_for_indexer_connected(
            &client,
            std::time::Duration::from_secs(15),
        )
        .await;
    }
    if !session_current(generation) {
        return;
    }
    match crate::stores::profiles::fetch_profiles_batch_native(pubkeys_to_warm).await {
        Ok(loaded) => {
            log::info!("warmup_profiles_from_network: loaded {} profiles", loaded.len());
        }
        Err(e) => log::warn!("Profile warmup failed: {e}"),
    }
    if !session_current(generation) {
        return;
    }
    // Fallback for signed-in user: if indexers had no Kind-0 (e.g. private/custom
    // relays), fetch directly from the user's own write relays now that
    // `USER_RELAYS_APPLIED` is true.
    let self_has_identity = crate::stores::profiles::get_cached_profile(pubkey_str)
        .is_some_and(|p| crate::stores::profiles::profile_has_identity(&p));
    if !self_has_identity
        && let Ok(Some((meta, created_at))) = nostr_client::fetch_metadata_targeted(
            pubkey_str,
            std::time::Duration::from_secs(6),
        )
        .await
    {
        if !session_current(generation) {
            return;
        }
        crate::stores::profiles::cache_profile(pubkey_str, &meta, Some(created_at));
    }
    if !session_current(generation) {
        return;
    }
    crate::stores::profiles::bump_cache_version();

    // Prefetch relay lists for all followed users to warm the coverage map.
    crate::stores::relay::coverage::prefetch_relay_lists_for_follows().await;
    if !session_current(generation) {
        return;
    }

    // Start the periodic profile sweep safety net (catches profiles missed
    // by the event-driven queue due to races, timeouts, or component
    // unmounts). It runs at 5s/15s/30s/120s after startup.
    crate::stores::profiles::start_profile_sweep();
}
