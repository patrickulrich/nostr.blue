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
    // into the central GlobalEntityStore graph (`NOTES`, `ADDRESSABLES`, `PROFILES`, `WOT`)
    // and relay coverage provenance.
    let _event_ingest_task = use_future(|| async move {
        loop {
            crate::stores::event_cache::INGEST_NOTIFY.notified().await;
            // Brief 16ms coalesce so backfill bursts batch cleanly on the UI thread.
            crate::platform::timer::sleep_ms(16).await;
            crate::stores::event_cache::drain_ingested_events();
        }
    });

    // Screen-scoped SubscriptionCoordinator coalescer for quoted/referenced
    // events plus lifecycle-aware visibility watcher (pauses coalescers after
    // 30s in background).
    let _coord_event_refs = use_future(crate::stores::subscription_coordinator::run_event_ref_finder_loop);
    let _visibility_watcher = use_future(|| async move {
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
        }
    });

    // Global Mostro session subscription across all routes.
    #[cfg(feature = "mostro")]
    crate::hooks::use_mostro_session::use_mostro_session();

    // Persist Mostro creation ledger to the unified NIP-78 p2p blob.
    #[cfg(feature = "mostro")]
    {
        let ledger_version =
            *crate::stores::mostro::creation_ledger::CREATION_LEDGER_VERSION.read();
        use_effect(use_reactive(
            &ledger_version,
            move |version| {
                spawn(async move {
                    let state = crate::stores::user_prefs::MOSTRO_PREFS_LOAD_STATE
                        .read()
                        .clone();
                    if !crate::stores::user_prefs::sidecar::version_watcher_allowed(
                        version,
                        crate::stores::auth_store::is_authenticated(),
                        &state,
                        "creation ledger → p2p blob",
                    ) {
                        return;
                    }
                    let _ =
                        crate::stores::user_prefs::sidecar::enqueue_mostro_from_signals().await;
                });
            },
        ));
    }

    // Back up Mostro mnemonic to the main NIP-78 encrypted blob when keys change.
    #[cfg(feature = "mostro")]
    {
        let keys_version = *crate::stores::mostro::keys::MOSTRO_KEYS_VERSION.read();
        use_effect(use_reactive(
            &keys_version,
            move |version| {
                spawn(async move {
                    let state =
                        crate::stores::user_prefs::USER_PREFS_STATE.read().clone();
                    if !crate::stores::user_prefs::sidecar::version_watcher_allowed(
                        version,
                        crate::stores::auth_store::is_authenticated(),
                        &state,
                        "Mostro keys → main blob",
                    ) {
                        return;
                    }
                    let _ =
                        crate::stores::user_prefs::sidecar::enqueue_main_from_signals().await;
                });
            },
        ));
    }

    // Navigate when the user taps an Android local notification (cold start or onNewIntent).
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
    }

    // Publish due NIP-37 scheduled posts every 30s while authenticated & online.
    let _scheduled_posts_loop = use_future(move || async move {
        loop {
            crate::platform::timer::sleep(std::time::Duration::from_secs(30)).await;
            if *crate::stores::ui::online_status::ONLINE_STATUS.peek() {
                crate::stores::content::scheduled_posts::publish_due_scheduled_posts().await;
            }
        }
    });

    #[cfg(feature = "mostro")]
    let _mostro_restore = use_future(move || async move {
        use crate::stores::mostro::restore::RestoreStage;
        let mut done = false;
        let mut failed_attempts = 0u32;
        loop {
            crate::platform::timer::sleep(std::time::Duration::from_secs(3)).await;
            if done {
                break;
            }
            if !*crate::stores::nostr_client::CLIENT_INITIALIZED.peek() {
                continue;
            }
            if crate::stores::mostro::try_get().is_none() {
                continue;
            }
            if crate::stores::mostro::try_get_node_config().is_none() {
                continue;
            }
            let stage = crate::stores::mostro::restore::RESTORE_STATE.peek().stage;
            match stage {
                RestoreStage::Done => {
                    done = true;
                }
                RestoreStage::Idle => {
                    let relays_ready = crate::stores::relay::wait_for_user_relays(
                        std::time::Duration::from_secs(10),
                        "mostro_restore",
                    )
                    .await;
                    if !relays_ready {
                        continue;
                    }
                    if let Err(e) = crate::stores::mostro::request_restore().await {
                        log::warn!("Mostro restore failed: {e}");
                        let _ = crate::stores::mostro::restore::request_last_trade_index().await;
                    }
                }
                RestoreStage::Failed => {
                    failed_attempts = failed_attempts.saturating_add(1);
                    let backoff_secs = std::cmp::min(
                        15u64.saturating_mul(2u64.saturating_pow(
                            failed_attempts.saturating_sub(1).min(5),
                        )),
                        300,
                    );
                    log::warn!(
                        "Mostro restore Failed (attempt {}); auto-retrying in {backoff_secs}s",
                        failed_attempts
                    );
                    crate::platform::timer::sleep(std::time::Duration::from_secs(backoff_secs))
                        .await;
                    {
                        let mut s = crate::stores::mostro::restore::RESTORE_STATE.write();
                        s.stage = RestoreStage::Idle;
                        s.last_error = None;
                        s.started_at = 0;
                    }
                }
                _ => {}
            }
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
    // runs an initial DM sync if none has completed yet, and maintains a single
    // non-churning live subscription for NIP-59 gift wraps (NIP-17 DMs + Marmot
    // kind-444 Welcomes) and legacy NIP-04 DMs so unread badges and OS alerts
    // work across every route.
    let mut bg_dm_relays: Signal<Vec<String>> = use_signal(Vec::new);
    use_effect(use_reactive(
        (
            &*crate::stores::nostr_client::CLIENT_INITIALIZED.read(),
            &crate::stores::auth_store::AUTH_STATE.read().is_authenticated,
            &*crate::stores::relay::USER_RELAYS_APPLIED.read(),
        ),
        move |(client_init, is_auth, relays_ready)| {
            if !client_init || !is_auth {
                bg_dm_relays.set(Vec::new());
                return;
            }
            if !relays_ready {
                return;
            }
            spawn(async move {
                if let Some(pk) = crate::stores::auth_store::get_pubkey() {
                    crate::stores::dms::load_read_state(&pk);
                }
                if let Err(e) = crate::stores::social::marmot_store::ensure_initialized_async().await {
                    log::debug!("Background MLS vault init skipped/failed: {e}");
                }
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    return;
                };
                let urls = crate::stores::relay::specialty::ensure_dm_relays_connected(&client).await;
                if !urls.is_empty() {
                    bg_dm_relays.set(urls);
                    if !crate::stores::dms::has_synced()
                        && let Err(e) = crate::stores::dms::init_dms().await {
                            log::debug!("Background initial DM sync skipped/failed: {e}");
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
        nostr::types::time::Timestamp::now() - std::time::Duration::from_secs(2 * 24 * 60 * 60)
    });
    let dm_live_mount_now = use_hook(nostr::types::time::Timestamp::now);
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
    let mls_live_since = use_hook(|| {
        nostr::types::time::Timestamp::now() - std::time::Duration::from_secs(24 * 60 * 60)
    });
    let (bg_mls_h_tags, bg_mls_relays) = if dm_our_pk.is_some() {
        crate::stores::social::marmot_store::active_subscription_targets()
    } else {
        (Vec::new(), Vec::new())
    };
    let bg_mls_filter = if dm_our_pk.is_some() && !bg_mls_h_tags.is_empty() {
        Some(
            nostr::filter::Filter::new()
                .kind(nostr::event::Kind::Custom(
                    nostrblue_marmot::marmot::KIND_GROUP_MESSAGE,
                ))
                .custom_tags(
                    nostr::filter::SingleLetterTag::from_char('h').expect("h is ASCII"),
                    bg_mls_h_tags,
                )
                .since(mls_live_since),
        )
    } else {
        None
    };
    crate::hooks::use_relay_subscription_to(
        bg_mls_filter,
        None,
        bg_mls_relays,
        move |event: &nostr::event::Event| {
            crate::stores::social::marmot_store::process_live_group_event(event.clone());
        },
    );

    rsx! {}
}

