use super::*;

#[cfg(feature = "desktop")]
static DESKTOP_CMD_RX: std::sync::LazyLock<
    tokio::sync::Mutex<
        Option<
            tokio::sync::mpsc::UnboundedReceiver<crate::platform::desktop_commands::DesktopCommand>,
        >,
    >,
> = std::sync::LazyLock::new(|| tokio::sync::Mutex::new(None));

/// Zero-DOM background watchers extracted out of [`Layout`] so bumps to
/// `PROFILE_QUEUE_VERSION`, `CREATION_LEDGER_VERSION`, `MOSTRO_KEYS_VERSION`,
/// or Mostro restore state never re-render the app shell or `<Outlet />`.
#[component]
pub(super) fn LayoutBackgroundWatchers(command_palette_open: Signal<bool>) -> Element {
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
              function sendHidden() {
                dioxus.send(true);
              }
              document.addEventListener('visibilitychange', sendState);
              window.addEventListener('pagehide', sendHidden);
              sendState();
              return new Promise((resolve) => {
                window.__nbVisibilityCleanup = () => {
                  document.removeEventListener('visibilitychange', sendState);
                  window.removeEventListener('pagehide', sendHidden);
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
                #[cfg(not(feature = "mobile_platform"))]
                crate::stores::privacy_lock::lock_on_background_if_enabled();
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

    // 5-second throttled capture-phase global activity watcher so active user
    // interactions (including inside modals calling `stop_propagation()`) keep
    // Privacy Lock's inactivity timer alive without per-event IPC overhead.
    let _activity_watcher = use_future(|| async move {
        let mut eval = document::eval(
            r#"
            (function() {
              if (window.__nbActivityCleanup) window.__nbActivityCleanup();
              let lastSent = 0;
              const THROTTLE_MS = 5000;
              const opts = { capture: true, passive: true };
              function onActivity() {
                const now = Date.now();
                if (now - lastSent >= THROTTLE_MS) {
                  lastSent = now;
                  dioxus.send(true);
                }
              }
              const events = ['pointerdown', 'keydown', 'touchstart', 'wheel'];
              for (const ev of events) {
                window.addEventListener(ev, onActivity, opts);
              }
              return new Promise((resolve) => {
                window.__nbActivityCleanup = () => {
                  for (const ev of events) {
                    window.removeEventListener(ev, onActivity, opts);
                  }
                  delete window.__nbActivityCleanup;
                  resolve();
                };
              });
            })();
            "#,
        );
        while eval.recv::<bool>().await.is_ok() {
            crate::stores::privacy_lock::record_user_activity();
        }
    });

    // Global capture-phase `Cmd/Ctrl+K` Command Palette listener.
    // Calls `e.preventDefault()` + `e.stopPropagation()` synchronously in JS so
    // the browser address bar / search shortcut is suppressed, and checks
    // `privacy_lock::is_scope_locked_sync(LockScope::App)` before opening.
    let _command_palette_shortcut = use_future(move || {
        let mut palette_open = command_palette_open;
        async move {
            let mut eval = document::eval(
                r#"
                (function() {
                  if (window.__nbCommandPaletteCleanup) window.__nbCommandPaletteCleanup();
                  function onKeyDown(e) {
                    if (e.isComposing) return;
                    if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && typeof e.key === 'string' && e.key.toLowerCase() === 'k') {
                      e.preventDefault();
                      e.stopPropagation();
                      dioxus.send(true);
                    }
                  }
                  window.addEventListener('keydown', onKeyDown, true);
                  return new Promise((resolve) => {
                    window.__nbCommandPaletteCleanup = () => {
                      window.removeEventListener('keydown', onKeyDown, true);
                      delete window.__nbCommandPaletteCleanup;
                      resolve();
                    };
                  });
                })();
                "#,
            );
            while eval.recv::<bool>().await.is_ok() {
                let currently_open = *palette_open.peek();
                let app_locked = crate::stores::privacy_lock::is_scope_locked_sync(
                    crate::stores::privacy_lock::LockScope::App,
                );
                let next = crate::routes::command_palette::next_palette_open_state(
                    currently_open,
                    app_locked,
                );
                if next != currently_open {
                    if next {
                        crate::stores::back_navigation::close_create_launcher();
                        let all_apps_was_open = *crate::stores::back_navigation::ALL_APPS_OPEN.peek();
                        if all_apps_was_open {
                            *crate::stores::back_navigation::ALL_APPS_OPEN.write() = false;
                        }
                        let switcher_was_open =
                            *crate::stores::back_navigation::ACCOUNT_SWITCHER_OPEN.peek();
                        if switcher_was_open {
                            *crate::stores::back_navigation::ACCOUNT_SWITCHER_OPEN.write() = false;
                        }
                    }
                    palette_open.set(next);
                }
            }
        }
    });

    use_drop(move || {
        let _ = document::eval(
            "if (window.__nbActivityCleanup) window.__nbActivityCleanup(); if (window.__nbVisibilityCleanup) window.__nbVisibilityCleanup(); if (window.__nbCommandPaletteCleanup) window.__nbCommandPaletteCleanup();",
        );
    });

    // Drain unified desktop commands (WebView proxy updates, notification clicks,
    // tray Show/Hide/Quit, MPRIS Raise/Quit, single-instance `nostr:` URI links).
    #[cfg(feature = "desktop")]
    {
        // Safe Linux system tray initialization via `TrayIconBuilder::new().build()`
        // (never `init_tray_icon()`, which panics on headless/GNOME environments without
        // AppIndicator). Falls back cleanly to `WindowCloses` on error.
        let _tray_handle = use_hook(|| {
            use dioxus::desktop::trayicon::menu::{Menu, MenuEvent, MenuItem};
            use dioxus::desktop::trayicon::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
            use crate::platform::desktop_commands::{send_desktop_command, DesktopCommand};

            let menu = Menu::new();
            let toggle_item = MenuItem::new("Show / Hide", true, None);
            let quit_item = MenuItem::new("Quit nostr.blue", true, None);
            let toggle_id = toggle_item.id().clone();
            let quit_id = quit_item.id().clone();
            if menu.append_items(&[&toggle_item, &quit_item]).is_err() {
                return None;
            }

            let mut builder = TrayIconBuilder::new()
                .with_tooltip("nostr.blue")
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(false);
            if let Ok(icon) = dioxus::desktop::default_icon() {
                builder = builder.with_icon(icon);
            }
            match builder.build() {
                Ok(tray) => {
                    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
                        if event.id == toggle_id {
                            send_desktop_command(DesktopCommand::ToggleWindow);
                        } else if event.id == quit_id {
                            send_desktop_command(DesktopCommand::QuitApp);
                        }
                    }));
                    TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| {
                        if let TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } = event
                        {
                            send_desktop_command(DesktopCommand::ToggleWindow);
                        }
                    }));
                    dioxus::desktop::window()
                        .set_close_behavior(dioxus::desktop::WindowCloseBehaviour::WindowHides);
                    Some(tray)
                }
                Err(err) => {
                    log::info!(
                        "System tray unavailable on this desktop environment ({err}); using normal window close"
                    );
                    dioxus::desktop::window()
                        .set_close_behavior(dioxus::desktop::WindowCloseBehaviour::WindowCloses);
                    None
                }
            }
        });

        // Validate restored window position against connected monitors once at mount
        // (guards against off-screen restoration when a secondary display is unplugged).
        use_hook(|| {
            let win = dioxus::desktop::window();
            if let Some(saved) = crate::platform::desktop_linux::load_window_geometry()
                && saved.x.is_some()
                && saved.y.is_some()
            {
                let monitors: Vec<(i32, i32, u32, u32)> = win
                    .window
                    .available_monitors()
                    .map(|m| {
                        let pos = m.position();
                        let size = m.size();
                        (pos.x, pos.y, size.width, size.height)
                    })
                    .collect();
                let clamped = saved.clamp_to_monitors(&monitors);
                if (clamped.x.is_none() || clamped.y.is_none())
                    && let Some(primary) = win.window.primary_monitor()
                {
                    let p = primary.position();
                    win.window.set_outer_position(
                        dioxus::desktop::tao::dpi::PhysicalPosition::new(p.x + 64, p.y + 64),
                    );
                }
            }
        });

        // Persist window geometry on resize/move/close (Dioxus built-in persistence is debug-only).
        // Debounce move/resize writes and flush immediately on close while preserving unmaximized bounds.
        // When hiding to the system tray (`WindowHides`), also engage Privacy Lock background re-lock
        // (explicitly excluding `WindowEvent::Focused(false)` so OS dialogs/keyrings don't falsely lock).
        let hides_on_close = _tray_handle.is_some();
        dioxus::desktop::use_wry_event_handler(move |event, _| {
            use dioxus::desktop::tao::event::{Event, WindowEvent};
            let is_close = matches!(
                event,
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                }
            );
            if is_close && hides_on_close {
                crate::stores::privacy_lock::lock_on_background_if_enabled();
            }
            if is_close
                || matches!(
                    event,
                    Event::WindowEvent {
                        event: WindowEvent::Resized(_) | WindowEvent::Moved(_),
                        ..
                    }
                )
            {
                let win = dioxus::desktop::window();
                let scale = win.window.scale_factor().max(1.0);
                let size = win.window.inner_size().to_logical::<f64>(scale);
                let pos = win.window.outer_position().ok();
                let geom = crate::platform::desktop_linux::WindowGeometry {
                    width: size.width,
                    height: size.height,
                    x: pos.map(|p| p.x),
                    y: pos.map(|p| p.y),
                    maximized: win.window.is_maximized(),
                };
                let is_fullscreen = win.window.fullscreen().is_some();
                crate::platform::desktop_linux::schedule_save_window_geometry(
                    geom,
                    is_fullscreen,
                    is_close,
                );
            }
        });

        let nav = use_navigator();
        let _desktop_command_loop = use_future(move || {
            let nav = nav;
            async move {
                // Apply any proxy that was already configured during cold boot
                // before LayoutBackgroundWatchers mounted.
                crate::apply_desktop_webview_proxy(
                    crate::platform::webview_proxy::current_webview_proxy_url().as_deref(),
                );
                // Retain the single-consumer desktop command receiver in a process-global
                // async mutex so unmounting/remounting `LayoutBackgroundWatchers` releases
                // the lock guard without dropping the receiver or losing queued commands.
                let mut rx_guard = DESKTOP_CMD_RX.lock().await;
                if rx_guard.is_none() {
                    *rx_guard = crate::platform::desktop_commands::take_desktop_command_rx();
                }
                let Some(rx) = rx_guard.as_mut() else {
                    return;
                };
                while let Some(cmd) = rx.recv().await {
                    use crate::platform::desktop_commands::DesktopCommand;
                    match cmd {
                        DesktopCommand::ApplyWebViewProxy(proxy_url) => {
                            crate::apply_desktop_webview_proxy(proxy_url.as_deref());
                        }
                        DesktopCommand::Navigate(path) => {
                            if path.starts_with('/') {
                                nav.push(path);
                            }
                            let win = dioxus::desktop::window();
                            win.set_visible(true);
                            win.set_minimized(false);
                            win.set_focus();
                        }
                        DesktopCommand::OpenNostrUri(uri) => {
                            navigate_desktop_deep_link(&nav, &uri);
                            let win = dioxus::desktop::window();
                            win.set_visible(true);
                            win.set_minimized(false);
                            win.set_focus();
                        }
                        DesktopCommand::ShowWindow => {
                            let win = dioxus::desktop::window();
                            win.set_visible(true);
                            win.set_minimized(false);
                            win.set_focus();
                        }
                        DesktopCommand::ToggleWindow => {
                            let win = dioxus::desktop::window();
                            if win.is_visible() {
                                crate::stores::privacy_lock::lock_on_background_if_enabled();
                                win.set_visible(false);
                            } else {
                                win.set_visible(true);
                                win.set_minimized(false);
                                win.set_focus();
                            }
                        }
                        DesktopCommand::QuitApp => {
                            let win = dioxus::desktop::window();
                            win.set_close_behavior(
                                dioxus::desktop::WindowCloseBehaviour::WindowCloses,
                            );
                            win.close();
                        }
                    }
                }
            }
        });
    }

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

    // Drain Web `Notification.onclick` navigation requests inside the Dioxus
    // component scope (mirroring `DesktopCommand::Navigate` and Android's
    // notification bridge) so clicks never invoke router APIs outside a scope
    // or hard-reload the tab, while respecting Privacy Lock `LockScope::App`.
    #[cfg(feature = "web")]
    {
        let nav = use_navigator();
        let _web_notif_nav = use_future(move || {
            let nav = nav;
            async move {
                loop {
                    let path = match crate::platform::os_notify::take_pending_notification_route() {
                        Some(p) => p,
                        None => {
                            crate::platform::os_notify::wait_for_pending_notification_route().await
                        }
                    };
                    if crate::stores::privacy_lock::is_scope_locked_sync(
                        crate::stores::privacy_lock::LockScope::App,
                    ) {
                        crate::platform::os_notify::push_pending_notification_route(path);
                        crate::platform::timer::sleep_ms(500).await;
                        continue;
                    }
                    nav.push(NavigationTarget::<String>::Internal(path));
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
    // BEFORE touching `EVENTS_PLACES_LOADER` so signed-out visitors, users with
    // reminders disabled, and users who have never had calendar events or `.ics`
    // feeds never eagerly download `chunk:events_places` on boot).
    let _calendar_reminders_loop = use_future(move || async move {
        use crate::stores::settings_store::{AppSettingsStoreExt, SETTINGS};
        crate::platform::timer::sleep(std::time::Duration::from_secs(5)).await;
        loop {
            let (reminders_enabled, has_ics_feeds) = {
                let cal = SETTINGS.resolve().calendar();
                let cal_peek = cal.peek();
                (
                    cal_peek.reminder_lead_minutes.unwrap_or(0) > 0,
                    cal_peek.external_ics_feeds.iter().any(|f| f.enabled),
                )
            };
            let has_calendar_events = crate::platform::storage::get::<bool>(
                "nb_has_any_calendar_events_v1",
            )
            .unwrap_or(false);
            if reminders_enabled
                && (has_calendar_events || has_ics_feeds)
                && crate::stores::auth_store::is_authenticated()
                && *crate::stores::nostr_client::CLIENT_INITIALIZED.peek()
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

    // Keep the unified multi-protocol inbox projection (`UNIFIED_CHAT_INDEX` +
    // `UNIFIED_CHAT_ROWS`) synchronized in this zero-DOM sibling watcher so
    // `Layout` and `<Outlet />` never re-render when messages arrive.
    use_effect(move || {
        crate::stores::social::unified_messages::track_unified_inbox_sources();
        crate::stores::social::unified_messages::sync_unified_inbox();
    });

    // Always-on DM & Marmot Welcome background watcher:
    // connects DM inbox relays once authenticated, loads persisted read cursors,
    // runs an initial full DM history sync BEFORE starting the live subscription
    // (so live EOSE cursors never truncate full history), reacts to mid-session
    // kind-10050 DM relay list edits without churning on kind-10002 edits, and
    // maintains a non-churning live subscription across every route gated by
    // the user's Settings -> Messages enabled feeds.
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
    let want_nip17_feed =
        crate::stores::dms::is_feed_enabled(nostrblue_protocol::messaging_types::ChatFeedType::Nip17);
    let want_nip04_feed =
        crate::stores::dms::is_feed_enabled(nostrblue_protocol::messaging_types::ChatFeedType::Nip04);
    let want_marmot_feed = crate::stores::dms::is_feed_enabled(
        nostrblue_protocol::messaging_types::ChatFeedType::Marmot,
    ) || *nostrblue_core::lifecycle::ACTIVE_MARMOT_WORKSPACE.read();
    let want_nip29_feed = crate::stores::dms::is_feed_enabled(
        nostrblue_protocol::messaging_types::ChatFeedType::Nip29,
    );
    let want_nip28_feed = crate::stores::dms::is_feed_enabled(
        nostrblue_protocol::messaging_types::ChatFeedType::Nip28,
    );
    let dm_feeds_on = want_nip17_feed || want_nip04_feed;

    // Opt-in NIP-29 (`kind 10009`) & NIP-28 (`kind 10005`) unified inbox bridge.
    // Fires ONLY when signed in, user relays are applied, and the user explicitly
    // toggled at least one of those protocols ON in `/settings/messages`.
    use_effect(use_reactive(
        (
            &*crate::stores::nostr_client::HAS_SIGNER.read(),
            &*crate::stores::relay::USER_RELAYS_APPLIED.read(),
            &want_nip29_feed,
            &want_nip28_feed,
            &active_auth_pk,
        ),
        move |(has_signer, relays_ready, nip29_on, nip28_on, _pk)| {
            if !has_signer || !relays_ready {
                return;
            }
            if !nip29_on && !nip28_on {
                spawn(async {
                    crate::stores::social::spaces_inbox_bridge::sync_enabled_spaces().await;
                });
                return;
            }
            spawn(async {
                crate::stores::social::spaces_inbox_bridge::sync_enabled_spaces().await;
            });
        },
    ));
    use_effect(use_reactive(
        (
            &*crate::stores::nostr_client::CLIENT_INITIALIZED.read(),
            &crate::stores::auth_store::AUTH_STATE.read().is_authenticated,
            &*crate::stores::nostr_client::HAS_SIGNER.read(),
            &*crate::stores::relay::USER_RELAYS_APPLIED.read(),
            &dm_metadata_key,
            &active_auth_pk,
            &dm_feeds_on,
            &want_marmot_feed,
        ),
        move |(
            client_init,
            is_auth,
            has_signer,
            relays_ready,
            _dm_meta,
            _pk,
            dm_on,
            marmot_on,
        )| {
            let any_enabled = dm_on || marmot_on;
            if !client_init || !is_auth || !has_signer || !any_enabled {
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
                if marmot_on
                    && let Err(e) = crate::stores::social::marmot_store::ensure_initialized_async().await
                {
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
                    // full history. Strictly gate DM history sync on NIP-17/NIP-04
                    // feeds so standalone Marmot never triggers legacy DM fetches.
                    if dm_on {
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
                    }
                    if !crate::stores::auth_store::session_current(session_gen) {
                        return;
                    }
                    if relays_changed {
                        bg_dm_relays.set(urls);
                    }
                }
                if marmot_on {
                    let _ = crate::stores::social::marmot_store::sync_welcomes_and_messages().await;
                }
            });
        },
    ));

    // Pinned per `(active_auth_pk, client_generation)` so live filters stay
    // stable across renders while refreshing cleanly across account switches
    // and client rebuilds.
    let client_gen = crate::stores::nostr_client::client_generation();
    let dm_live_two_days_ago = crate::hooks::use_pinned_since_with_lookback(
        (active_auth_pk.clone(), client_gen),
        2 * 24 * 60 * 60,
    );
    let dm_live_mount_now = crate::hooks::use_pinned_since((active_auth_pk.clone(), client_gen));
    let dm_our_pk = if crate::stores::auth_store::AUTH_STATE.read().is_authenticated
        && *crate::stores::nostr_client::HAS_SIGNER.read()
    {
        crate::stores::nostr_client::get_cached_pubkey().ok()
    } else {
        None
    };
    let (bg_dm_filter_a, bg_dm_filter_b) = match dm_our_pk {
        Some(our_pk) => {
            let mut inbox_kinds: Vec<nostr::event::Kind> = Vec::with_capacity(2);
            if want_nip17_feed || want_marmot_feed {
                inbox_kinds.push(nostr::event::Kind::GiftWrap);
            }
            if want_nip04_feed {
                inbox_kinds.push(nostr::event::Kind::EncryptedDirectMessage);
            }
            let filter_a = (!inbox_kinds.is_empty()).then(|| {
                nostr::filter::Filter::new()
                    .kinds(inbox_kinds)
                    .pubkey(our_pk)
                    .since(dm_live_two_days_ago)
            });
            let filter_b = want_nip04_feed.then(|| {
                nostr::filter::Filter::new()
                    .kind(nostr::event::Kind::EncryptedDirectMessage)
                    .author(our_pk)
                    .since(dm_live_mount_now)
            });
            (filter_a, filter_b)
        }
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

    // Live Marmot MLS `kind 445` subscription is isolated in child component
    // `MarmotLiveWatcher` below so `MARMOT_GROUPS` updates never re-render
    // `AppWatchers` and subscriptions stay gated on `HAS_SIGNER` + `USER_RELAYS_APPLIED`.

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
        MarmotRouteScopeSync {}
        MarmotLiveWatcher { want_marmot_feed }
        CallSignalingWatcher {}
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

/// Zero-DOM route-scope synchronizer that keeps `ACTIVE_MARMOT_WORKSPACE`
/// aligned with `Route::section() == Section::Marmot` without unmount races
/// across `/marmot`, `/marmot/new`, `/marmot/:group_id`, `/marmot/:group_id/info`,
/// and `/marmot/devices`.
#[component]
fn MarmotRouteScopeSync() -> Element {
    let route = use_route::<crate::routes::Route>();
    let in_marmot = matches!(route.section(), crate::routes::Section::Marmot);
    use_effect(use_reactive(&in_marmot, move |active| {
        if *nostrblue_core::lifecycle::ACTIVE_MARMOT_WORKSPACE.peek() != active {
            *nostrblue_core::lifecycle::ACTIVE_MARMOT_WORKSPACE.write() = active;
        }
    }));
    rsx! {}
}

/// Isolated live Marmot MLS `kind 445` watcher extracted out of [`AppWatchers`]
/// so `MARMOT_GROUPS` reactivity never triggers full-shell watcher re-renders.
/// Strictly gated on `HAS_SIGNER` + `USER_RELAYS_APPLIED` + `use_stale_guard()`.
#[component]
fn MarmotLiveWatcher(want_marmot_feed: bool) -> Element {
    let client_init = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
    let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    let auth_state = crate::stores::auth_store::AUTH_STATE.read();
    let is_auth = auth_state.is_authenticated;
    let active_auth_pk = auth_state.pubkey.clone();
    drop(auth_state);
    let ready = client_init && has_signer && relays_applied && is_auth && want_marmot_feed;

    let client_gen = crate::stores::nostr_client::client_generation();
    let mls_live_since = crate::hooks::use_pinned_since_with_lookback(
        (active_auth_pk, client_gen),
        24 * 60 * 60,
    );
    let per_relay_mls_routes = if ready {
        crate::stores::social::marmot_store::active_subscription_targets_by_relay()
    } else {
        Vec::new()
    };
    let raw_mls_relays: Vec<String> = per_relay_mls_routes
        .iter()
        .map(|(url, _)| url.clone())
        .collect();
    let mut bg_mls_relays: Signal<Vec<nostr::types::url::RelayUrl>> = use_signal(Vec::new);
    let connect_guard = crate::hooks::use_stale_guard();
    let retention_guard = crate::hooks::use_stale_guard();

    // Periodic off-UI disappearing-message retention & maintenance sweep (60s)
    // so expired messages vanish from open chats and inbox previews live.
    use_effect(use_reactive(&ready, move |is_ready| {
        let stamp = retention_guard.bump();
        if !is_ready {
            return;
        }
        let session_gen = crate::stores::auth_store::session_generation();
        spawn(async move {
            loop {
                crate::platform::timer::sleep_ms(60_000).await;
                if retention_guard.is_stale(stamp)
                    || !crate::stores::auth_store::session_current(session_gen)
                {
                    break;
                }
                let _ = crate::stores::social::marmot_store::sweep_expired_messages().await;
                let _ = crate::stores::dms::sweep_expired_messages();
                crate::stores::social::marmot_store::run_maintenance_pass_if_due(
                    session_gen,
                    false,
                )
                .await;
            }
        });
    }));

    use_effect(use_reactive(
        (&ready, &raw_mls_relays),
        move |(is_ready, target_urls)| {
            if !is_ready || target_urls.is_empty() {
                if !bg_mls_relays.peek().is_empty() {
                    bg_mls_relays.set(Vec::new());
                }
                return;
            }
            let session_gen = crate::stores::auth_store::session_generation();
            let stamp = connect_guard.bump();
            spawn(async move {
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    return;
                };
                for r in &target_urls {
                    let upgraded = crate::utils::relay::upgrade_to_secure_relay_url(r);
                    if crate::stores::relay::coverage::is_connectable_public_relay_url(&upgraded) {
                        crate::services::admission_policy::record_relay_purpose(
                            &upgraded,
                            crate::services::admission_policy::AuthRelayPurpose::MarmotGroup,
                        );
                    }
                }
                let mut next = crate::stores::relay::coverage::ensure_gossip_relays_connected(
                    &client,
                    &target_urls,
                )
                .await;
                if connect_guard.is_stale(stamp)
                    || !crate::stores::auth_store::session_current(session_gen)
                {
                    return;
                }
                next.sort();
                next.dedup();
                if *bg_mls_relays.peek() != next {
                    bg_mls_relays.set(next);
                }
            });
        },
    ));

    let connected_mls_set: std::collections::HashSet<nostr::types::url::RelayUrl> =
        bg_mls_relays.read().iter().cloned().collect();
    let bg_mls_targets: Vec<(String, Vec<nostr::filter::Filter>)> = if ready {
        // Canonicalize every group relay through `resolve_effective_relay_urls`
        // (honoring ws→wss upgrades, E2E override, `.onion` proxy gate, and
        // blocklist) before matching against `connected_mls_set`.
        let mut canonical_routes: std::collections::BTreeMap<
            nostr::types::url::RelayUrl,
            std::collections::BTreeSet<String>,
        > = std::collections::BTreeMap::new();
        for (relay_url, h_tags) in per_relay_mls_routes {
            if h_tags.is_empty() {
                continue;
            }
            for canonical in crate::stores::nostr_client::resolve_effective_relay_urls(&[relay_url])
            {
                if connected_mls_set.contains(&canonical) {
                    canonical_routes
                        .entry(canonical)
                        .or_default()
                        .extend(h_tags.iter().cloned());
                }
            }
        }
        canonical_routes
            .into_iter()
            .map(|(canonical_url, h_set)| {
                let h_tags: Vec<String> = h_set.into_iter().collect();
                let filters: Vec<nostr::filter::Filter> = h_tags
                    .chunks(crate::stores::social::marmot_store::GROUP_BATCH_ROUTES)
                    .map(|chunk| {
                        nostr::filter::Filter::new()
                            .kind(nostr::event::Kind::MlsGroupMessage)
                            .custom_tags(
                                nostr::filter::SingleLetterTag::LOWERCASE_H,
                                chunk.to_vec(),
                            )
                            .since(mls_live_since)
                    })
                    .collect();
                (canonical_url.to_string(), filters)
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

    rsx! {}
}

/// Isolated opt-in NIP-AC (`kind:21059`) ephemeral call-signaling watcher.
///
/// Subscribes strictly when `CLIENT_INITIALIZED && HAS_SIGNER && USER_RELAYS_APPLIED`
/// AND the user has explicitly enabled WebRTC calls (`SETTINGS.calls.calls_enabled`).
/// Uses a pinned real-time `since` (`now - 20s`, no multi-day lookback) and stamps
/// `call_store::set_watcher_init_timestamp(now)` on activation to block pre-startup replays.
#[component]
fn CallSignalingWatcher() -> Element {
    use crate::stores::settings_store::{AppSettingsStoreExt, SETTINGS};
    use nostrblue_protocol::nips::nip_ac::{KIND_CALL_WRAP, MAX_EVENT_AGE_SECONDS};

    let client_init = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
    let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    let calls_enabled = SETTINGS.resolve().calls().read().calls_enabled;
    let auth_state = crate::stores::auth_store::AUTH_STATE.read();
    let is_auth = auth_state.is_authenticated;
    let active_auth_pk = auth_state.pubkey.clone();
    drop(auth_state);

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

    let ready = client_init && is_auth && has_signer && relays_applied && calls_enabled;
    let my_pk = if ready {
        crate::stores::nostr_client::get_cached_pubkey().ok()
    } else {
        None
    };

    let client_gen = crate::stores::nostr_client::client_generation();
    let pinned_since = crate::hooks::use_pinned_since_with_lookback(
        (ready, active_auth_pk.clone(), client_gen),
        MAX_EVENT_AGE_SECONDS,
    );

    let mut call_relays: Signal<Vec<String>> = use_signal(Vec::new);
    let connect_guard = crate::hooks::use_stale_guard();

    use_effect(use_reactive(
        (&ready, &dm_metadata_key, &active_auth_pk, &client_gen),
        move |(is_ready, _dm_meta, _pk, _client_gen)| {
            let stamp = connect_guard.bump();
            if !is_ready {
                if !call_relays.peek().is_empty() {
                    call_relays.set(Vec::new());
                }
                crate::stores::call_store::set_watcher_init_timestamp(0);
                return;
            }
            let now = crate::platform::timestamp::now_secs();
            crate::stores::call_store::set_watcher_init_timestamp(now);
            let session_gen = crate::stores::auth_store::session_generation();
            spawn(async move {
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    return;
                };
                let mut urls =
                    crate::stores::relay::specialty::ensure_dm_relays_connected(&client).await;
                if connect_guard.is_stale(stamp)
                    || !crate::stores::auth_store::session_current(session_gen)
                {
                    return;
                }
                for read_url in crate::stores::relay::get_read_relays() {
                    if !urls.contains(&read_url) {
                        urls.push(read_url);
                    }
                }
                urls.sort();
                urls.dedup();
                if *call_relays.peek() != urls {
                    call_relays.set(urls);
                }
            });
        },
    ));

    let filter = my_pk.map(|pk| {
        nostr::filter::Filter::new()
            .kind(nostr::event::Kind::Custom(KIND_CALL_WRAP))
            .pubkey(pk)
            .since(pinned_since)
    });

    let target_urls = call_relays.read().clone();
    crate::hooks::use_relay_subscription_to(
        filter,
        None,
        target_urls,
        move |event: &nostr::event::Event| {
            let event = event.clone();
            spawn(async move {
                crate::stores::call_store::handle_incoming_wrap(event, false, false).await;
            });
        },
    );

    rsx! {}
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
    #[cfg(not(any(
        feature = "cashu",
        feature = "scruple",
        feature = "bch",
        feature = "spark"
    )))]
    if path_matches_prefix(base, "/wallet") {
        return true;
    }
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

#[cfg(feature = "desktop")]
fn navigate_desktop_deep_link(nav: &dioxus::router::Navigator, raw_uri: &str) {
    use nostrblue_protocol::deep_links::{
        resolve_incoming_deep_link, strip_nostr_scheme, DeepLinkError,
    };
    match resolve_incoming_deep_link(raw_uri) {
        Ok(path) => {
            let (clean_path, invite_opt) =
                nostrblue_protocol::deep_links::split_address_invite_from_path(&path);
            if let Some((addr, code)) = invite_opt {
                nostrblue_core::stores::ui::set_pending_group_invite(&addr, code);
            }
            nav.push(NavigationTarget::<String>::Internal(clean_path));
        }
        Err(DeepLinkError::PrivateKeyRejected) => {
            nav.push(Route::ProtocolOpen {
                uri: Some("nostr:nsec1blocked".to_string()),
            });
        }
        Err(err) => {
            log::warn!("Rejected incoming desktop deep link: {err}");
            if strip_nostr_scheme(raw_uri).is_some() {
                nav.push(Route::ProtocolOpen {
                    uri: Some(raw_uri.to_string()),
                });
            }
        }
    }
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
            let (clean_path, invite_opt) =
                nostrblue_protocol::deep_links::split_address_invite_from_path(&path);
            if let Some((addr, code)) = invite_opt {
                nostrblue_core::stores::ui::set_pending_group_invite(&addr, code);
            }
            nav.push(NavigationTarget::<String>::Internal(clean_path));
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

