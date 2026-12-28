use super::*;

/// Zero-DOM background watchers extracted out of [`Layout`] so bumps to
/// `PROFILE_QUEUE_VERSION`, `CREATION_LEDGER_VERSION`, `MOSTRO_KEYS_VERSION`,
/// or Mostro restore state never re-render the app shell or `<Outlet />`.
#[component]
pub(super) fn LayoutBackgroundWatchers() -> Element {
    // Drain PROFILE_REQUEST_QUEUE via a single Notify-driven coalescing task
    // gated directly on `wait_until_coalescers_active()` (no double-debouncing,
    // zero component re-renders, zero stacked timers).
    let _profile_drain_task = use_future(|| async move {
        loop {
            crate::stores::profiles::PROFILE_QUEUE_NOTIFY.notified().await;
            crate::stores::subscription_coordinator::wait_until_coalescers_active().await;
            crate::platform::timer::sleep_ms(150).await;
            crate::stores::profiles::drain_profile_queue().await;
        }
    });

    // Drain off-runtime ingested events from NotificationDispatcher / publish_queue
    // into the central GlobalEntityStore graph (`NOTES`, `PROFILES`, `WOT`)
    // and relay coverage provenance in time-sliced batches so backfill bursts
    // never block browser/UI frames.
    let _event_ingest_task = use_future(|| async move {
        loop {
            crate::stores::event_cache::INGEST_NOTIFY.notified().await;
            // Brief 16ms coalesce so backfill bursts batch cleanly on the UI thread.
            crate::platform::timer::sleep_ms(16).await;
            loop {
                let (_, has_more) =
                    crate::stores::event_cache::drain_ingested_events_budgeted(64, 4);
                if !has_more {
                    break;
                }
                crate::platform::timer::sleep_ms(0).await;
            }
        }
    });

    // Coordinated memory-pressure trim watcher (Android `onTrimMemory` JNI
    // bridge + extended background visibility).
    let _memory_trim_task = use_future(|| async move {
        loop {
            let code = crate::platform::memory_pressure::wait_for_memory_pressure().await;
            if let Some(level) = crate::stores::memory_trim::TrimLevel::from_pressure_code(code) {
                crate::stores::memory_trim::trim_caches(level);
            }
        }
    });

    // Screen-scoped SubscriptionCoordinator coalescer for quoted/referenced
    // events plus lifecycle-aware visibility watcher (pauses coalescers after
    // 30s in background and triggers a moderate cache trim after 60s hidden).
    let _coord_event_refs =
        use_future(crate::stores::subscription_coordinator::run_event_ref_finder_loop);
    let _coord_addr_refs =
        use_future(crate::stores::subscription_coordinator::run_coord_ref_finder_loop);
    let _coord_poll_votes =
        use_future(crate::stores::subscription_coordinator::run_poll_votes_coalescer_loop);
    let _coord_poll_votes_live =
        use_future(crate::stores::subscription_coordinator::run_poll_votes_live_loop);
    let _visibility_watcher = use_future(|| async move {
        let hidden_gen = std::rc::Rc::new(std::cell::Cell::new(0u64));
        let mut eval = document::eval(
            r#"
            (function() {
              if (window.__nbVisibilityCleanup) window.__nbVisibilityCleanup();
              function sendState() {
                dioxus.send(document.hidden === true);
              }
              document.addEventListener('visibilitychange', sendState);
              sendState();
              return new Promise((resolve) => {
                window.__nbVisibilityCleanup = () => {
                  document.removeEventListener('visibilitychange', sendState);
                  delete window.__nbVisibilityCleanup;
                  resolve();
                };
              });
            })();
            "#,
        );
        while let Ok(hidden) = eval.recv::<bool>().await {
            crate::stores::subscription_coordinator::set_app_visibility(hidden);
            let next_gen = hidden_gen.get().wrapping_add(1);
            hidden_gen.set(next_gen);
            if hidden {
                let gen_ref = std::rc::Rc::clone(&hidden_gen);
                spawn(async move {
                    crate::platform::timer::sleep(std::time::Duration::from_secs(60)).await;
                    if gen_ref.get() == next_gen {
                        crate::platform::memory_pressure::notify_memory_pressure(
                            crate::platform::memory_pressure::TRIM_MODERATE,
                        );
                    }
                });
            }
        }
    });

    // Navigate when the user taps an Android local notification, incoming deep link,
    // or Android ACTION_SEND / ACTION_SEND_MULTIPLE share intent (cold start or onNewIntent).
    #[cfg(feature = "mobile_platform")]
    {
        let nav = use_navigator();
        let _android_notif_nav = use_future(move || {
            let nav = nav;
            async move {
                let mut rx = crate::platform::android_connectivity::subscribe_notification_route();
                if let Some(route) =
                    crate::platform::android_connectivity::take_pending_notification_route()
                {
                    nav.push(route);
                }
                while rx.changed().await.is_ok() {
                    if let Some(route) = rx.borrow().clone() {
                        nav.push(route);
                    }
                }
            }
        });
        let _android_deep_link_nav = use_future(move || {
            let nav = nav;
            async move {
                if let Some(uri) = crate::platform::android_intents::take_pending_deep_link() {
                    navigate_android_deep_link(&nav, &uri);
                }
                loop {
                    let uri = crate::platform::android_intents::wait_for_deep_link().await;
                    navigate_android_deep_link(&nav, &uri);
                }
            }
        });
        let _android_incoming_share_nav = use_future(move || {
            let nav = nav;
            async move {
                let open_batch = |batch: crate::platform::android_intents::AndroidIncomingShareBatch| {
                    let batch_id = batch.batch_id.clone();
                    let payload =
                        crate::stores::ui::incoming_share::IncomingSharePayload::from_android_batch(
                            batch,
                        );
                    let prev = crate::stores::ui::incoming_share::PENDING_INCOMING_SHARE
                        .write()
                        .replace(payload);
                    if let Some(prev_payload) = prev
                        && let crate::stores::ui::incoming_share::IncomingShareOrigin::AndroidBatch(
                            prev_id,
                        ) = prev_payload.origin
                        && prev_id != batch_id
                    {
                        crate::platform::android_intents::cleanup_staged_share_batch(&prev_id);
                    }
                    nav.push(Route::ShareIntake {
                        id: Some(batch_id),
                        title: None,
                        text: None,
                        url: None,
                    });
                };
                if let Some(batch) = crate::platform::android_intents::take_pending_incoming_share()
                {
                    open_batch(batch);
                }
                loop {
                    let batch = crate::platform::android_intents::wait_for_incoming_share().await;
                    open_batch(batch);
                }
            }
        });
    }

    // Hydrate NIP-37 scheduled posts on sign-in & every ~5 min, and publish due
    // scheduled posts every 30s while authenticated & online.
    let _scheduled_posts_loop = use_future(move || async move {
        let mut last_hydrated_gen: Option<u64> = None;
        let mut last_hydrated_at: u64 = 0;
        crate::platform::timer::sleep(std::time::Duration::from_secs(5)).await;
        loop {
            if *crate::stores::ui::online_status::ONLINE_STATUS.peek() {
                let can_hydrate = crate::stores::auth_store::is_authenticated()
                    && *crate::stores::nostr_client::HAS_SIGNER.peek()
                    && *crate::stores::nostr_client::CLIENT_INITIALIZED.peek()
                    && *crate::stores::relay::USER_RELAYS_APPLIED.peek();
                if can_hydrate {
                    let cur_gen = crate::stores::auth_store::session_generation();
                    let now = crate::platform::timestamp::now_secs();
                    let needs_hydrate = last_hydrated_gen != Some(cur_gen)
                        || now.saturating_sub(last_hydrated_at) >= 300;
                    if needs_hydrate {
                        match crate::stores::content::scheduled_posts::hydrate_scheduled_posts_from_relays().await {
                            Ok(_) => {
                                last_hydrated_gen = Some(cur_gen);
                                last_hydrated_at = now;
                            }
                            Err(e) => {
                                log::debug!("Scheduled posts NIP-37 hydration skipped: {e}");
                            }
                        }
                    }
                }
                crate::stores::content::scheduled_posts::publish_due_scheduled_posts().await;
            }
            crate::platform::timer::sleep(std::time::Duration::from_secs(30)).await;
        }
    });

    // Global 60-second OS calendar reminder watcher (split-safe: strictly gated
    // BEFORE touching `EVENTS_PLACES_LOADER` so signed-out visitors and users
    // with reminders disabled never load `chunk:events_places`).
    let _calendar_reminders_loop = use_future(move || async move {
        use crate::stores::settings_store::{AppSettingsStoreExt, SETTINGS};
        crate::platform::timer::sleep(std::time::Duration::from_secs(5)).await;
        loop {
            let reminders_enabled = SETTINGS
                .resolve()
                .calendar()
                .peek()
                .reminder_lead_minutes
                .unwrap_or(0)
                > 0;
            if reminders_enabled
                && crate::stores::auth_store::is_authenticated()
                && *crate::stores::nostr_client::CLIENT_INITIALIZED.peek()
                && *crate::stores::relay::USER_RELAYS_APPLIED.peek()
                && *crate::stores::ui::online_status::ONLINE_STATUS.peek()
                && crate::routes::events_places_split::ensure_events_places_loaded().await
            {
                nostrblue_core::lifecycle::run_calendar_reminders_tick_hook().await;
            }
            crate::platform::timer::sleep(std::time::Duration::from_secs(60)).await;
        }
    });

    // Warm the local 2-hop WoT + follow-authored NIP-56 report index from the
    // local DB whenever the user signs in and their relay lists are ready.
    use_effect(move || {
        let is_auth = crate::stores::auth_store::AUTH_STATE.read().is_authenticated;
        let relays_ready = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if is_auth && relays_ready {
            spawn(async move {
                crate::stores::social::wot_store::refresh_local_wot_from_db().await;
            });
        }
    });

    // Always-on DM & Marmot Welcome background watcher:
    // connects DM inbox relays once authenticated, loads persisted read cursors,
    // runs an initial full DM history sync BEFORE starting the live subscription
    // (so live EOSE cursors never truncate full history), reacts to mid-session
    // kind-10050 DM relay list edits without churning on kind-10002 edits, and
    // maintains a non-churning live subscription across every route.
    let mut bg_dm_relays: Signal<Vec<String>> = use_signal(Vec::new);
    let dm_metadata_key: Vec<String> = {
        let mut list = crate::stores::relay::USER_RELAY_METADATA
            .read()
            .as_ref()
            .map(|m| m.dm_relays.clone())
            .unwrap_or_default();
        list.sort();
        list.dedup();
        list
    };
    let active_auth_pk = crate::stores::auth_store::AUTH_STATE.read().pubkey.clone();
    use_effect(use_reactive(
        (
            &*crate::stores::nostr_client::CLIENT_INITIALIZED.read(),
            &crate::stores::auth_store::AUTH_STATE.read().is_authenticated,
            &*crate::stores::relay::USER_RELAYS_APPLIED.read(),
            &dm_metadata_key,
            &active_auth_pk,
        ),
        move |(client_init, is_auth, relays_ready, _dm_meta, _pk)| {
            if !client_init || !is_auth {
                if !bg_dm_relays.peek().is_empty() {
                    bg_dm_relays.set(Vec::new());
                }
                return;
            }
            if !relays_ready {
                return;
            }
            let session_gen = crate::stores::auth_store::session_generation();
            spawn(async move {
                if let Some(pk) = crate::stores::auth_store::get_pubkey() {
                    crate::stores::dms::load_read_state(&pk);
                }
                if let Err(e) = crate::stores::social::marmot_store::ensure_initialized_async().await {
                    log::debug!("Background MLS vault init skipped/failed: {e}");
                }
                if !crate::stores::auth_store::session_current(session_gen) {
                    return;
                }
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    return;
                };
                let mut urls =
                    crate::stores::relay::specialty::ensure_dm_relays_connected(&client).await;
                if !crate::stores::auth_store::session_current(session_gen) {
                    return;
                }
                urls.sort();
                urls.dedup();
                if !urls.is_empty() {
                    let prev_urls = bg_dm_relays.peek().clone();
                    let relays_changed = prev_urls != urls;
                    let had_prior_relays = !prev_urls.is_empty();

                    // Run the initial full history sync BEFORE setting `bg_dm_relays`
                    // so `"dms:live"` never writes a live EOSE cursor that truncates
                    // full history. Even if initial sync errors transiently, STILL
                    // set `bg_dm_relays` afterward so live DMs stay active.
                    if !crate::stores::dms::has_synced() {
                        if let Err(e) = crate::stores::dms::ensure_dms_synced().await {
                            log::debug!("Background initial DM sync skipped/failed: {e}");
                        }
                    } else if had_prior_relays && relays_changed {
                        // Mid-session kind-10050 change: catch up on newly added DM relays.
                        if let Err(e) = crate::stores::dms::init_dms().await {
                            log::debug!("Mid-session DM relay change catch-up failed: {e}");
                        }
                    }
                    if !crate::stores::auth_store::session_current(session_gen) {
                        return;
                    }
                    if relays_changed {
                        bg_dm_relays.set(urls);
                    }
                }
                if !crate::stores::social::marmot_store::MARMOT_GROUPS.peek().is_empty() {
                    let _ = crate::stores::social::marmot_store::sync_welcomes_and_messages().await;
                }
            });
        },
    ));

    // Pinned once per layout mount so incoming events never mutate the filter
    // and tear down the live subscription.
    let dm_live_two_days_ago = use_hook(|| {
        let now = crate::platform::timestamp::now_secs();
        nostr::types::time::Timestamp::from(now.saturating_sub(2 * 24 * 60 * 60))
    });
    let dm_live_mount_now = use_hook(|| {
        nostr::types::time::Timestamp::from(crate::platform::timestamp::now_secs())
    });
    let dm_our_pk = if crate::stores::auth_store::AUTH_STATE.read().is_authenticated {
        crate::stores::nostr_client::get_cached_pubkey().ok()
    } else {
        None
    };
    let (bg_dm_filter_a, bg_dm_filter_b) = match dm_our_pk {
        Some(our_pk) => (
            Some(
                nostr::filter::Filter::new()
                    .kinds([
                        nostr::event::Kind::GiftWrap,
                        nostr::event::Kind::EncryptedDirectMessage,
                    ])
                    .pubkey(our_pk)
                    .since(dm_live_two_days_ago),
            ),
            Some(
                nostr::filter::Filter::new()
                    .kind(nostr::event::Kind::EncryptedDirectMessage)
                    .author(our_pk)
                    .since(dm_live_mount_now),
            ),
        ),
        None => (None, None),
    };
    let bg_dm_urls = bg_dm_relays.read().clone();
    crate::hooks::use_relay_subscription_to_holder(
        "dms:live",
        bg_dm_filter_a,
        None,
        bg_dm_urls.clone(),
        move |event: &nostr::event::Event| {
            let event = event.clone();
            spawn(async move {
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    return;
                };
                let Ok(our_pk) = crate::stores::nostr_client::get_cached_pubkey() else {
                    return;
                };
                crate::stores::dms::handle_live_dm_event(event, our_pk.to_hex(), client).await;
            });
        },
    );
    crate::hooks::use_relay_subscription_to_holder(
        "dms:live",
        bg_dm_filter_b,
        None,
        bg_dm_urls,
        move |event: &nostr::event::Event| {
            let event = event.clone();
            spawn(async move {
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    return;
                };
                let Ok(our_pk) = crate::stores::nostr_client::get_cached_pubkey() else {
                    return;
                };
                crate::stores::dms::handle_live_dm_event(event, our_pk.to_hex(), client).await;
            });
        },
    );

    // Always-on live Marmot MLS `kind 445` subscription across all joined groups'
    // `0x8004` relays, using a mount-pinned `since` cursor so incoming messages
    // never tear down or churn the subscription.
    //
    // Group `0x8004` relays may not be in the user's NIP-65 READ pool, so we
    // add & connect them as session-persistent `GOSSIP` relays first (avoiding
    // `RelayNotFound` drops in `use_relay_subscription_to`).
    let mls_live_since = use_hook(|| {
        nostr::types::time::Timestamp::from(
            crate::platform::timestamp::now_secs().saturating_sub(24 * 60 * 60),
        )
    });
    let per_relay_mls_routes = if dm_our_pk.is_some() {
        crate::stores::social::marmot_store::active_subscription_targets_by_relay()
    } else {
        Vec::new()
    };
    let raw_mls_relays: Vec<String> = per_relay_mls_routes
        .iter()
        .map(|(url, _)| url.clone())
        .collect();
    let mut bg_mls_relays: Signal<Vec<String>> = use_signal(Vec::new);
    use_effect(use_reactive(
        (
            &*crate::stores::nostr_client::CLIENT_INITIALIZED.read(),
            &crate::stores::auth_store::AUTH_STATE.read().is_authenticated,
            &raw_mls_relays,
        ),
        move |(client_init, is_auth, target_urls)| {
            if !client_init || !is_auth || target_urls.is_empty() {
                if !bg_mls_relays.peek().is_empty() {
                    bg_mls_relays.set(Vec::new());
                }
                return;
            }
            let session_gen = crate::stores::auth_store::session_generation();
            spawn(async move {
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    return;
                };
                let connected = crate::stores::relay::coverage::ensure_gossip_relays_connected(
                    &client,
                    &target_urls,
                )
                .await;
                if !crate::stores::auth_store::session_current(session_gen) {
                    return;
                }
                let mut next: Vec<String> = connected.into_iter().map(|u| u.to_string()).collect();
                next.sort();
                next.dedup();
                if *bg_mls_relays.peek() != next {
                    bg_mls_relays.set(next);
                }
            });
        },
    ));
    let connected_mls_set: std::collections::HashSet<String> =
        bg_mls_relays.read().iter().cloned().collect();
    let bg_mls_targets: Vec<(String, Vec<nostr::filter::Filter>)> = if dm_our_pk.is_some() {
        per_relay_mls_routes
            .into_iter()
            .filter(|(relay_url, h_tags)| {
                !h_tags.is_empty() && connected_mls_set.contains(relay_url)
            })
            .map(|(relay_url, h_tags)| {
                let filters: Vec<nostr::filter::Filter> = h_tags
                    .chunks(crate::stores::social::marmot_store::GROUP_BATCH_ROUTES)
                    .map(|chunk| {
                        nostr::filter::Filter::new()
                            .kind(nostr::event::Kind::Custom(
                                nostrblue_protocol::marmot_types::KIND_GROUP_MESSAGE,
                            ))
                            .custom_tags(
                                nostr::filter::SingleLetterTag::from_char('h').expect("h is ASCII"),
                                chunk.to_vec(),
                            )
                            .since(mls_live_since)
                    })
                    .collect();
                (relay_url, filters)
            })
            .collect()
    } else {
        Vec::new()
    };
    crate::hooks::use_relay_subscription_targets(
        bg_mls_targets,
        None,
        move |event: &nostr::event::Event| {
            crate::stores::social::marmot_store::process_live_group_event(event.clone());
        },
    );

    // Immediately hydrate Kind-0 metadata for the active signed-in user AND
    // every saved roster account as soon as the Nostr client initializes (or
    // when switching accounts / entering a password-locked preview), so the
    // sidebar, mobile drawer, and Settings → Saved Accounts never linger on
    // raw pubkey placeholders until visiting a profile page.
    let client_initialized = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
    let active_auth_pubkey = crate::stores::auth_store::AUTH_STATE.read().pubkey.clone();
    let account_hydrate_guard = crate::hooks::use_stale_guard();
    use_effect(use_reactive(
        (&client_initialized, &active_auth_pubkey),
        move |(client_ready, active_pk)| {
            if !client_ready {
                return;
            }
            let mut target_pks: std::collections::HashSet<nostr::key::PublicKey> =
                std::collections::HashSet::new();
            if let Some(ref pk_hex) = active_pk
                && let Ok(pk) = nostr::key::PublicKey::parse(pk_hex)
            {
                target_pks.insert(pk);
            }
            for acct in crate::stores::account_roster::load_roster() {
                if let Ok(pk) = nostr::key::PublicKey::parse(&acct.pubkey_hex) {
                    target_pks.insert(pk);
                }
            }
            if target_pks.is_empty() {
                return;
            }
            let stamp = account_hydrate_guard.bump();
            spawn(async move {
                // Local SDK DB first for instant frame-0 paint before indexers connect.
                if let Some(ref pk_hex) = active_pk
                    && let Ok(pk) = nostr::key::PublicKey::parse(pk_hex)
                {
                    let _ = crate::stores::profiles::warm_profile_from_db(pk).await;
                }
                if account_hydrate_guard.is_stale(stamp) {
                    return;
                }
                if let Err(e) =
                    crate::stores::profiles::fetch_profiles_batch_native(target_pks).await
                {
                    log::debug!("Account/roster Kind-0 hydration failed: {e}");
                }
                if !account_hydrate_guard.is_stale(stamp) {
                    crate::stores::profiles::bump_cache_version();
                }
            });
        },
    ));

    rsx! {
        {
            #[cfg(feature = "nests")]
            {
                if *nostrblue_core::lifecycle::NEST_ROOM_ACTIVE.read() {
                    rsx! { crate::routes::extras_split::NestSessionHostLazy {} }
                } else {
                    rsx! {}
                }
            }
            #[cfg(not(feature = "nests"))]
            {
                rsx! {}
            }
        }
    }
}

#[cfg(feature = "mobile_platform")]
#[allow(dead_code)]
fn path_matches_prefix(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#'))
}

/// Returns `true` when an incoming `https://nostr.blue/...` App Link targets a
/// route compiled out of the active build flavor (for example, wallet or Mostro
/// routes on the `playstore` flavor), preventing single-segment paths from
/// falling through into `Route::AddressViewer` with a confusing Not Found error.
#[cfg(feature = "mobile_platform")]
fn is_feature_disabled_app_link_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let base = lower.split(['?', '#']).next().unwrap_or(&lower);
    #[cfg(not(feature = "cashu"))]
    if path_matches_prefix(base, "/cashuwallet") {
        return true;
    }
    #[cfg(not(feature = "scruple"))]
    if path_matches_prefix(base, "/scruplewallet") {
        return true;
    }
    #[cfg(not(feature = "bch"))]
    if path_matches_prefix(base, "/bchwallet") {
        return true;
    }
    #[cfg(not(feature = "spark"))]
    if path_matches_prefix(base, "/sparkwallet") {
        return true;
    }
    #[cfg(not(feature = "mostro"))]
    if path_matches_prefix(base, "/mostro")
        || path_matches_prefix(base, "/p2p")
        || path_matches_prefix(base, "/settings/mostro")
        || path_matches_prefix(base, "/settings/p2p")
    {
        return true;
    }
    #[cfg(not(feature = "ai_chat"))]
    if path_matches_prefix(base, "/ai-chat") || path_matches_prefix(base, "/settings/ai") {
        return true;
    }
    #[cfg(not(feature = "marketplace"))]
    if path_matches_prefix(base, "/marketplace") {
        return true;
    }
    #[cfg(not(feature = "code_hosting"))]
    if path_matches_prefix(base, "/code") {
        return true;
    }
    #[cfg(not(feature = "podcasts"))]
    if path_matches_prefix(base, "/podcast") {
        return true;
    }
    #[cfg(not(feature = "nests"))]
    if path_matches_prefix(base, "/nests") {
        return true;
    }
    #[cfg(not(feature = "scripture"))]
    if path_matches_prefix(base, "/faith")
        || path_matches_prefix(base, "/bible")
        || path_matches_prefix(base, "/quran")
    {
        return true;
    }
    #[cfg(not(feature = "weather"))]
    if path_matches_prefix(base, "/weather") {
        return true;
    }
    #[cfg(not(feature = "places"))]
    if path_matches_prefix(base, "/places") || path_matches_prefix(base, "/deflock") {
        return true;
    }
    #[cfg(not(feature = "chess"))]
    if path_matches_prefix(base, "/games/chess") {
        return true;
    }
    let _ = base;
    false
}

#[cfg(feature = "mobile_platform")]
fn navigate_android_deep_link(nav: &dioxus::router::Navigator, raw_uri: &str) {
    use nostrblue_protocol::deep_links::{
        resolve_incoming_deep_link, strip_nostr_scheme, DeepLinkError,
    };
    match resolve_incoming_deep_link(raw_uri) {
        Ok(path) => {
            if is_feature_disabled_app_link_path(&path) {
                log::info!("Incoming App Link targets disabled build feature; opening Home");
                nav.push(Route::Home {
                    list: String::new(),
                });
                return;
            }
            nav.push(NavigationTarget::<String>::Internal(path));
        }
        Err(DeepLinkError::PrivateKeyRejected) => {
            // Never place a real private key into router URLs or navigation history.
            nav.push(Route::ProtocolOpen {
                uri: Some("nostr:nsec1blocked".to_string()),
            });
        }
        Err(err) => {
            log::warn!("Rejected incoming Android deep link: {err}");
            if strip_nostr_scheme(raw_uri).is_some() {
                nav.push(Route::ProtocolOpen {
                    uri: Some(raw_uri.to_string()),
                });
            }
        }
    }
}

