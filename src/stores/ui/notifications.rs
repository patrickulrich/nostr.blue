use crate::platform::storage;
use crate::stores::{auth_store, nostr_client, settings_store, subscription_manager};
use crate::utils::notification_nip78;
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nostr_sdk::prelude::{Filter, FromBech32, Kind, PublicKey, SingleLetterTag, SubscriptionId, EventId};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
const NOTIFICATIONS_CHECKED_AT_KEY: &str = "notifications_checked_at";
/// Minimum interval between NIP-78 publishes (10 minutes)
const PUBLISH_THROTTLE_SECONDS: i64 = 10 * 60;
/// Global signal to track unread notification count
pub static UNREAD_COUNT: GlobalSignal<usize> = Signal::global(|| 0);
/// Track the current real-time subscription ID
pub static SUBSCRIPTION_ID: GlobalSignal<Option<SubscriptionId>> = Signal::global(|| None);
/// The live mention subscription, tagged with the realtime generation that
/// issued it — a superseded re-arm loop must only ever close its own.
static REALTIME_SUB: GlobalSignal<
    Option<(u64, crate::stores::subscription_manager::SpawnedSubscription)>,
> = Signal::global(|| None);
/// e/q-tag helper subscriptions (replies/quotes to own notes), likewise
/// tagged per generation.
static ETAG_QTAG_SUBS: GlobalSignal<
    Vec<(u64, crate::stores::subscription_manager::SpawnedSubscription)>,
> = Signal::global(Vec::new);
/// Realtime generation: bumped by every `start_realtime_subscription` and
/// `stop_realtime_subscription`. A loop or listener armed for generation N
/// stands down as soon as it reads a different value (superseded or
/// stopped) — it never re-arms a subscription somebody else owns.
static REALTIME_GENERATION: AtomicU64 = AtomicU64::new(0);
/// Set synchronously by `stop_realtime_subscription` and cleared by
/// `start_realtime_subscription`: the explicit "stopped on purpose" verdict
/// that outranks every re-arm decision.
static REALTIME_STOPPED: AtomicBool = AtomicBool::new(false);
/// How often the realtime mention subscription is re-armed (seconds): a
/// fresh REQ with `since` = last sync, so a relay that silently dropped the
/// REQ never leaves the badge dead until restart. Matches the 600 s the
/// subscription used to auto-close after — with nobody re-issuing it.
const REALTIME_REARM_INTERVAL_SECS: u64 = 600;
/// Retry delay when issuing the subscription fails outright.
const REALTIME_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(30);
/// Lookback cap for the mention `since` (seconds): bounds the backfill on
/// fresh installs where the last-checked pointer is still 0.
const REALTIME_LOOKBACK_SECS: u64 = 7 * 86400;
/// Own-note ids packed into one e/q-tag filter (64 hex chars each, so one
/// REQ carries ~13 KiB of ids across its two filters).
const ETAG_QTAG_IDS_PER_FILTER: usize = 100;
/// Hard cap on tracked e/q-tag subscriptions (own ids are capped at 500 by
/// the lookup below — previously up to 20 untracked REQs, 50 ids at a time).
const ETAG_QTAG_MAX_SUBSCRIPTIONS: usize = 5;
/// Per-filter result cap for the e/q-tag REQs (unchanged from before).
const ETAG_QTAG_FILTER_LIMIT: usize = 100;
/// When true, the unread badge is derived from the SDK database via
/// `nostr_client::observe` (initial catch-up of offline events + debounced
/// live re-queries through a re-derivable unread-since-last-checked window).
const OBSERVE_BADGE_ENABLED: bool = true;
static OBSERVE_BADGE_GUARD: GlobalSignal<
    Option<crate::stores::nostr_client::observe::ObserveGuard>,
> = Signal::global(|| None);
/// Global signal to track when notifications were last checked
/// Timestamp in Unix seconds (i64)
pub static NOTIFICATIONS_CHECKED_AT: GlobalSignal<i64> = Signal::global(|| 0);
/// Snapshot of `NOTIFICATIONS_CHECKED_AT` immediately before the user opened
/// `/notifications`, so newly arrived items stay visually highlighted as unread
/// during that visit.
pub static PREVIOUS_CHECKED_AT: GlobalSignal<i64> = Signal::global(|| 0);
/// Track when we last published a NIP-78 event (for throttling)
pub static LAST_PUBLISHED_AT: GlobalSignal<i64> = Signal::global(|| 0);

static NOTIFIED_OS_EVENTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<EventId>>> =
    std::sync::OnceLock::new();

fn notified_os_events() -> &'static std::sync::Mutex<std::collections::HashSet<EventId>> {
    NOTIFIED_OS_EVENTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

/// Clear the in-memory OS notification dedup set (called on account reset).
pub fn clear_notified_event_ids() {
    notified_os_events()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Record `id` as already OS-notified; returns `true` iff it was newly added.
fn claim_os_notify_id(id: EventId) -> bool {
    let mut set = notified_os_events()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if set.len() > 2_048 {
        set.clear();
    }
    set.insert(id)
}

fn dispatch_os_alert_for_event(event: &nostr::event::Event) {
    use crate::platform::os_notify::{self, NotifyKind};
    if !claim_os_notify_id(event.id) {
        return;
    }
    match event.kind {
        Kind::TextNote => {
            let is_reply = crate::utils::event::is_thread_reply(event);
            let kind = if is_reply {
                NotifyKind::Reply
            } else {
                NotifyKind::Mention
            };
            let title = if is_reply {
                "New reply"
            } else {
                "New mention"
            };
            let body = if event.content.trim().is_empty() {
                "Someone tagged you in a note"
            } else {
                event.content.trim()
            };
            os_notify::send(kind, title, body, Some("/notifications"), false);
        }
        Kind::ZapReceipt => {
            let Some(my_pk) = crate::stores::auth_store::get_pubkey()
                .and_then(|hex| nostr::key::PublicKey::from_hex(&hex).ok())
            else {
                return;
            };
            let Some(z) = crate::services::aggregation::verified_zap(event, None) else {
                return;
            };
            if z.recipient != my_pk {
                return;
            }
            let body = if z.amount_sats() > 0 {
                format!("You received {} sats ⚡", z.amount_sats())
            } else {
                "You received a zap ⚡".to_string()
            };
            os_notify::send(
                NotifyKind::Zap,
                "Zap received",
                &body,
                Some("/notifications"),
                false,
            );
        }
        _ => {}
    }
}
/// Set the unread notification count
pub fn set_unread_count(count: usize) {
    *UNREAD_COUNT.write() = count;
}
/// Get the current unread count
pub fn get_unread_count() -> usize {
    *UNREAD_COUNT.read()
}
/// Clear the unread notification count (when user views notifications)
pub fn clear_unread_count() {
    *UNREAD_COUNT.write() = 0;
}
/// Increment unread count
pub fn increment_unread_count() {
    *UNREAD_COUNT.write() += 1;
}
/// Load the last checked timestamp from localStorage and update the signal
pub fn load_checked_at() {
    let timestamp = storage::get::<i64>(NOTIFICATIONS_CHECKED_AT_KEY).unwrap_or(0);
    *NOTIFICATIONS_CHECKED_AT.write() = timestamp;
    log::debug!(
        "Loaded notifications checked_at from localStorage: {}",
        timestamp
    );
}
/// Get the current checked_at timestamp
pub fn get_checked_at() -> i64 {
    *NOTIFICATIONS_CHECKED_AT.read()
}
/// Get the `checked_at` watermark captured just before the current visit to
/// `/notifications`, used to highlight unread notifications.
pub fn get_previous_checked_at() -> i64 {
    *PREVIOUS_CHECKED_AT.read()
}
/// Set the checked_at timestamp, updating both the signal and localStorage
/// Optionally publishes to NIP-78 if sync is enabled (throttled to once per 10 min)
pub fn set_checked_at(timestamp: i64) {
    let prev = *NOTIFICATIONS_CHECKED_AT.peek();
    if prev > 0 && timestamp > prev {
        *PREVIOUS_CHECKED_AT.write() = prev;
    }
    *NOTIFICATIONS_CHECKED_AT.write() = timestamp;
    if let Err(e) = storage::set(NOTIFICATIONS_CHECKED_AT_KEY, &timestamp) {
        log::error!("Failed to save checked_at to localStorage: {}", e);
    }
    log::debug!("Set notifications checked_at: {}", timestamp);
    clear_unread_count();
    crate::platform::spawn::spawn_forever_catch_unwind(
        "notifications_publish_checked_at",
        async move {
            publish_checked_at_if_enabled(timestamp).await;
        },
    );
}
/// Publish checked_at to NIP-78 if sync is enabled and throttle allows
async fn publish_checked_at_if_enabled(timestamp: i64) {
    let settings = settings_store::SETTINGS.peek();
    if !settings.sync_notifications {
        log::debug!("NIP-78 sync disabled, skipping publish");
        return;
    }
    drop(settings);
    if !auth_store::is_authenticated() {
        log::debug!("Not authenticated, skipping NIP-78 publish");
        return;
    }
    let last_published = *LAST_PUBLISHED_AT.peek();
    let time_since_last = timestamp - last_published;
    if last_published > 0 && time_since_last < PUBLISH_THROTTLE_SECONDS {
        log::debug!(
            "Throttled NIP-78 publish (last: {} seconds ago, need: {})",
            time_since_last,
            PUBLISH_THROTTLE_SECONDS
        );
        return;
    }
    let _client = match nostr_client::get_client() {
        Some(c) => c,
        None => {
            log::error!("No client available for NIP-78 publish");
            return;
        }
    };
    let builder = notification_nip78::create_checked_at_event(timestamp);
    let event = match crate::stores::publish_queue::signing::sign_event_builder(builder).await {
        Ok(e) => e,
        Err(e) => {
            log::error!("Failed to sign checked_at: {}", e);
            return;
        }
    };
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("notification".to_string()),
        None,
        std::collections::HashMap::new(),
    ).await;
    *LAST_PUBLISHED_AT.write() = timestamp;
    // The unified blob carries the pointer too (the snapshot reads the
    // signal `set_checked_at` already updated) — under the same throttle.
    crate::stores::user_prefs::sidecar::enqueue_main_from_signals().await;
}
/// Fetch and merge notification checked_at from NIP-78 relays
/// Merges relay timestamp with localStorage (uses maximum of both)
/// Should be called on login after load_checked_at()
pub async fn fetch_and_merge_from_nip78() {
    let settings = settings_store::SETTINGS.read();
    if !settings.sync_notifications {
        log::debug!("NIP-78 sync disabled, skipping fetch");
        return;
    }
    drop(settings);
    if !auth_store::is_authenticated() {
        log::debug!("Not authenticated, skipping NIP-78 fetch");
        return;
    }
    let client = match nostr_client::get_client() {
        Some(c) => c,
        None => {
            log::error!("No client available for NIP-78 fetch");
            return;
        }
    };
    let my_pubkey_str = match auth_store::get_pubkey() {
        Some(pk) => pk,
        None => {
            log::error!("Cannot fetch NIP-78: no pubkey");
            return;
        }
    };
    let my_pubkey = match PublicKey::from_bech32(&my_pubkey_str)
        .or_else(|_| PublicKey::from_hex(&my_pubkey_str))
    {
        Ok(pk) => pk,
        Err(e) => {
            log::error!("Invalid pubkey for NIP-78 fetch: {}", e);
            return;
        }
    };
    let generation = auth_store::session_generation();
    let filter = Filter::new()
        .author(my_pubkey)
        .kind(Kind::from(30078_u16))
        .identifier("notifications_checked_at")
        .limit(1);
    nostr_client::ensure_relays_ready(&client).await;
    // Gate: ensure the user's NIP-65 outbox relays are in the pool before
    // fetching, so we query the right relays (not the bootstrap set).
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "notifications::fetch_and_merge_from_nip78",
    )
    .await;
    let fetched = crate::stores::nostr_client::fetch_newest_with_quorum(
        &client,
        filter,
        std::time::Duration::from_secs(6),
    )
    .await;
    // A load that outlived its session must not apply the previous
    // account's data under the next one.
    if !auth_store::session_current(generation) {
        log::info!("Notification pointer load: session changed during fetch, not applying");
        return;
    }
    match fetched {
        Ok(Some(event)) => {
            if let Some(relay_timestamp) = notification_nip78::parse_checked_at_event(&event) {
                let local_timestamp = get_checked_at();
                let merged_timestamp = relay_timestamp.max(local_timestamp);
                log::info!(
                    "Fetched NIP-78 checked_at: relay={}, local={}, merged={}",
                    relay_timestamp,
                    local_timestamp,
                    merged_timestamp
                );
                if merged_timestamp > local_timestamp {
                    *NOTIFICATIONS_CHECKED_AT.write() = merged_timestamp;
                    if let Err(e) = storage::set(NOTIFICATIONS_CHECKED_AT_KEY, &merged_timestamp)
                    {
                        log::error!("Failed to save merged checked_at: {}", e);
                    }
                }
            } else {
                log::warn!("Failed to parse NIP-78 checked_at event");
            }
        }
        Ok(None) => {
            log::info!("No NIP-78 checked_at event found on relays");
        }
        Err(e) => {
            log::warn!("Failed to fetch NIP-78 checked_at: {}", e);
        }
    }
}

/// Start real-time notification subscription (limit: 20 for recent notifications only)
/// This should be called once when the app initializes and user is authenticated
///
/// Supersedes whatever is running: the generation bump stands any live
/// re-arm loop down at its next check, its REQs are closed here, and a new
/// [`run_realtime_rearm_loop`] takes over. The loop owns the subscription
/// from here on — nothing else needs to re-arm it.
pub async fn start_realtime_subscription() {
    let is_authenticated = auth_store::is_authenticated();
    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    if !is_authenticated || !client_initialized {
        log::warn!(
            "Cannot start notification subscription: not authenticated or client not initialized"
        );
        return;
    }
    let my_pubkey_str = match auth_store::get_pubkey() {
        Some(pk) => pk,
        None => {
            log::error!("Cannot start notification subscription: no pubkey");
            return;
        }
    };
    let my_pubkey = match PublicKey::from_bech32(&my_pubkey_str)
        .or_else(|_| PublicKey::from_hex(&my_pubkey_str))
    {
        Ok(pk) => pk,
        Err(e) => {
            log::error!("Invalid pubkey for notification subscription: {}", e);
            return;
        }
    };
    if nostr_client::get_client().is_none() {
        log::error!("Cannot start notification subscription: no client");
        return;
    }
    // Supersede any running loop: the bump makes it stand down at its next
    // check, and retiring here closes its REQs. Both the published id and
    // the guard slots are emptied before the first await below.
    REALTIME_STOPPED.store(false, Ordering::SeqCst);
    let generation = REALTIME_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    *SUBSCRIPTION_ID.write() = None;
    retire_realtime_subscriptions(None).await;

    // Wait for user relay lists before subscribing (prevents empty subscriptions on NIP-46 mobile)
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "start_realtime_subscription",
    )
    .await;

    // Re-check after await: a newer start, a stop, or a logout may have
    // landed during the relay wait.
    if !realtime_generation_is_live(generation) {
        log::debug!("Notification subscription start {generation} superseded during relay wait");
        return;
    }
    if auth_store::get_pubkey().as_deref() != Some(my_pubkey_str.as_str()) {
        log::warn!("Pubkey changed during relay wait, aborting notification subscription");
        return;
    }

    // Phase 6 first consumer (staged): DB-derived unread badge via observe.
    // Same event universe as the live counter below (mention kinds, p-tag =
    // me, own-author events excluded in the callback), but the count comes
    // from a re-derivable unread-since-last-checked DB query — so offline
    // arrivals are counted on boot and "mark checked" resets the window.
    if OBSERVE_BADGE_ENABLED {
        let client = match nostr_client::get_client() {
            Some(c) => c,
            None => return,
        };
        nostr_client::ensure_relays_ready(&client).await;
        let holder_since = crate::stores::subscription_coordinator::holder_since_for_client(
            "notifications:live",
            &client,
        )
        .await
        .map(|ts| ts.saturating_sub(120))
        .unwrap_or(0);
        let since_secs = realtime_since(crate::platform::timestamp::now_secs(), get_checked_at())
            .max(holder_since);
        let my_pk = my_pubkey;
        let kinds = vec![
            Kind::TextNote,
            Kind::Repost,
            Kind::Reaction,
            Kind::ZapReceipt,
            Kind::Custom(nostrblue_protocol::attestations::KIND_ATTESTATION_REQUEST),
        ];
        // Live signal: static, wide (7-day clamped) window.
        let signal_filter = Filter::new()
            .kinds(kinds.clone())
            .pubkey(my_pubkey)
            .since(nostr::types::time::Timestamp::from(since_secs));
        let make_query: crate::stores::nostr_client::observe::MakeQueryFilter = Arc::new(
            move || {
                let checked = realtime_since(
                    crate::platform::timestamp::now_secs(),
                    get_checked_at(),
                );
                Filter::new()
                    .kinds(kinds.clone())
                    .pubkey(my_pk)
                    .since(nostr::types::time::Timestamp::from(checked))
            },
        );
        let my_pk_count = my_pubkey;
        let initialized_snapshot = Arc::new(AtomicBool::new(false));
        let on_events: Arc<dyn Fn(Vec<nostr::event::Event>) + Send + Sync> = Arc::new(
            move |events: Vec<nostr::event::Event>| {
                let first_pass = !initialized_snapshot.swap(true, Ordering::SeqCst);
                let mut count = 0usize;
                for event in &events {
                    if event.pubkey == my_pk_count {
                        continue;
                    }
                    count += 1;
                    if first_pass {
                        // Mark already-present backlog events as seen so boot
                        // doesn't fire OS banners for historical items.
                        let _ = claim_os_notify_id(event.id);
                    } else {
                        dispatch_os_alert_for_event(event);
                    }
                }
                set_unread_count(count);
            },
        );
        match crate::stores::nostr_client::observe::observe_with_client(
            client.clone(),
            signal_filter,
            make_query,
            on_events,
        )
        .await
        {
            Ok(guard) => {
                if !realtime_generation_is_live(generation)
                    || auth_store::get_pubkey().as_deref() != Some(my_pubkey_str.as_str())
                {
                    log::debug!(
                        "Notification observe badge superseded during setup (gen {generation}); shutting down"
                    );
                    guard.shutdown().await;
                    return;
                }
                log::info!("Notification badge observing (phase 6 staged)");
                let prev = OBSERVE_BADGE_GUARD.write().replace(guard);
                if let Some(prev) = prev {
                    prev.shutdown().await;
                }
                let client_for_etag = client.clone();
                spawn(async move {
                    spawn_etag_qtag_subscriptions(client_for_etag, my_pubkey, generation).await;
                });
            }
            Err(e) => {
                log::error!("observe badge failed, falling back to live counter: {e}");
                // Fall through to the live-counter path below.
            }
        }
        if OBSERVE_BADGE_GUARD.read().is_some() {
            return;
        }
    }

    log::info!("Starting real-time notification subscription using gossip (limit: 20)");
    crate::platform::spawn::spawn_forever_catch_unwind(
        "notif_rearm_loop",
        run_realtime_rearm_loop(my_pubkey, generation),
    );
}

/// `since` for a (re-)armed mention subscription: the later of the 7-day
/// lookback floor and the last-checked pointer ("last sync" — the unread
/// counter ignores events at or before it anyway, so a re-arm never re-pulls
/// more history than the initial arm did).
fn realtime_since(now_secs: u64, checked_at: i64) -> u64 {
    now_secs
        .saturating_sub(REALTIME_LOOKBACK_SECS)
        .max(checked_at.max(0) as u64)
}

/// True while `generation` is still the live one and no stop was requested.
fn realtime_generation_is_live(generation: u64) -> bool {
    !REALTIME_STOPPED.load(Ordering::SeqCst)
        && REALTIME_GENERATION.load(Ordering::SeqCst) == generation
}

/// Re-arm decision once a listener has ended or the interval elapsed: only
/// a still-signed-in session that was neither stopped on purpose nor
/// superseded by a newer arm gets a fresh subscription.
fn should_rearm(
    stopped_deliberately: bool,
    authenticated: bool,
    generation_changed: bool,
) -> bool {
    !stopped_deliberately && authenticated && !generation_changed
}

/// Clear the published id if it belongs to `id` — never a newer arm's.
fn clear_published_subscription_id(id: &SubscriptionId) {
    let is_mine = SUBSCRIPTION_ID.read().as_ref() == Some(id);
    if is_mine {
        *SUBSCRIPTION_ID.write() = None;
    }
}

/// Take the live mention subscription when `generation` owns it — or whoever
/// owns it when `None` (`stop`). Synchronous: no await may follow inside.
fn take_realtime_sub(generation: Option<u64>) -> Option<crate::stores::subscription_manager::SpawnedSubscription> {
    let mut slot = REALTIME_SUB.write();
    let owned = match slot.as_ref() {
        Some((owner, _)) => generation.is_none_or(|g| g == *owner),
        None => false,
    };
    if owned {
        slot.take().map(|(_, sub)| sub)
    } else {
        None
    }
}

/// Take the e/q-tag helpers owned by `generation` — all of them when `None`.
fn take_etag_qtag_subscriptions(
    generation: Option<u64>,
) -> Vec<crate::stores::subscription_manager::SpawnedSubscription> {
    let mut slot = ETAG_QTAG_SUBS.write();
    let mut taken = Vec::new();
    let mut kept = Vec::new();
    for (owner, sub) in slot.drain(..) {
        if generation.is_none_or(|g| g == owner) {
            taken.push(sub);
        } else {
            kept.push((owner, sub));
        }
    }
    *slot = kept;
    taken
}

/// Close the live mention subscription and the e/q-tag helpers owned by
/// `generation` (every one when `None`). Both slots are emptied
/// synchronously before the first await, so a re-entrant
/// `start_realtime_subscription` during the shutdown awaits never observes
/// a stale id.
async fn retire_realtime_subscriptions(generation: Option<u64>) {
    let sub = take_realtime_sub(generation);
    let helpers = take_etag_qtag_subscriptions(generation);
    let observe_guard = if generation.is_none() {
        OBSERVE_BADGE_GUARD.write().take()
    } else {
        None
    };
    if let Some(sub) = &sub {
        clear_published_subscription_id(sub.sub_id());
    }
    if let Some(sub) = sub {
        sub.shutdown().await;
    }
    if let Some(guard) = observe_guard {
        guard.shutdown().await;
    }
    for helper in helpers {
        helper.shutdown().await;
    }
}

/// Re-arm loop for the realtime mention subscription. Owns it end to end:
/// issue, wait for the stream to end OR the re-arm interval, close, decide,
/// repeat with `since` = last sync.
///
/// Previously the REQ auto-closed 600 s after EOSE and nothing re-issued it
/// (the end hook only cleared ids), so live notifications silently stopped
/// after ten minutes until restart. The REQ is long-lived now: this loop
/// closes it itself, which the SDK only honours for non-auto-closing REQs.
async fn run_realtime_rearm_loop(my_pubkey: PublicKey, generation: u64) {
    use futures::FutureExt;
    let interval = std::time::Duration::from_secs(REALTIME_REARM_INTERVAL_SECS);
    loop {
        if !realtime_generation_is_live(generation) || !auth_store::is_authenticated() {
            log::debug!("Notification re-arm loop {generation}: standing down");
            return;
        }
        // Resolved per arm: a client rebuild must not leave us on a dead client.
        let client = match nostr_client::get_client() {
            Some(c) => c,
            None => {
                log::warn!(
                    "Notification re-arm loop {generation}: no client yet, retrying in {:?}",
                    REALTIME_RETRY_DELAY
                );
                crate::platform::timer::sleep(REALTIME_RETRY_DELAY).await;
                if realtime_generation_is_live(generation) {
                    continue;
                }
                return;
            }
        };
        nostr_client::ensure_relays_ready(&client).await;
        if !realtime_generation_is_live(generation) {
            return;
        }
        let holder_since = crate::stores::subscription_coordinator::holder_since_for_client(
            "notifications:live",
            &client,
        )
        .await
        .map(|ts| ts.saturating_sub(120))
        .unwrap_or(0);
        let since_secs = realtime_since(crate::platform::timestamp::now_secs(), get_checked_at())
            .max(holder_since);
        let filter = Filter::new()
            .kinds(vec![
                Kind::TextNote,
                Kind::Repost,
                Kind::Reaction,
                Kind::ZapReceipt,
                Kind::Custom(nostrblue_protocol::attestations::KIND_ATTESTATION_REQUEST),
            ])
            .pubkey(my_pubkey)
            .since(nostr::types::time::Timestamp::from(since_secs))
            .limit(20);
        let (end_tx, end_rx) = tokio::sync::oneshot::channel::<()>();
        // The end hook is `Fn()` and may be invoked more than once; the
        // one-shot sender can only be taken once, so it lives behind a mutex.
        let end_tx = std::sync::Mutex::new(Some(end_tx));
        let my_pubkey_clone = my_pubkey;
        let armed = subscription_manager::spawn_subscription_forever_with_end(
            client.clone(),
            subscription_manager::SubTarget::Auto(filter),
            // Long-lived: this loop closes and re-issues the REQ itself.
            None,
            // Stand down as soon as a newer generation (or a stop) lands.
            #[allow(clippy::arc_with_non_send_sync)]
            std::sync::Arc::new(std::sync::Mutex::new(Box::new(move || {
                REALTIME_GENERATION.load(Ordering::SeqCst) != generation
            }))),
            #[allow(clippy::arc_with_non_send_sync)]
            std::sync::Arc::new(std::sync::Mutex::new(Box::new(
                move |event: &nostr::event::Event| {
                    if event.pubkey == my_pubkey_clone {
                        return;
                    }
                    let checked_at = get_checked_at();
                    let event_timestamp = event.created_at.as_secs() as i64;
                    if event_timestamp > checked_at {
                        log::debug!(
                            "New notification received: kind={}, from={}, created_at={}",
                            event.kind,
                            event.pubkey,
                            event_timestamp
                        );
                        increment_unread_count();
                        dispatch_os_alert_for_event(event);
                    }
                },
            ))),
            // Stream-end hook: wake the loop (dispatcher drain on a client
            // rebuild, raw stream end, …). The re-arm decision is the
            // loop's, not the hook's.
            #[allow(clippy::arc_with_non_send_sync)]
            std::sync::Arc::new(std::sync::Mutex::new(Box::new(move || {
                let taken = end_tx.lock().ok().and_then(|mut guard| guard.take());
                let _ = taken.map(|tx| tx.send(()));
            }))),
        )
        .await;
        let sub = match armed {
            Ok(sub) => {
                crate::stores::subscription_coordinator::register_subscription_holder(
                    sub.sub_id(),
                    "notifications:live",
                );
                sub
            }
            Err(e) => {
                log::error!(
                    "Failed to start notification subscription: {e}; retrying in {:?}",
                    REALTIME_RETRY_DELAY
                );
                crate::platform::timer::sleep(REALTIME_RETRY_DELAY).await;
                if should_rearm(
                    REALTIME_STOPPED.load(Ordering::SeqCst),
                    auth_store::is_authenticated(),
                    REALTIME_GENERATION.load(Ordering::SeqCst) != generation,
                ) {
                    continue;
                }
                return;
            }
        };

        log::info!(
            "Real-time notification subscription armed (generation {generation}): {:?}",
            sub.sub_id()
        );
        *SUBSCRIPTION_ID.write() = Some(sub.sub_id().clone());
        *REALTIME_SUB.write() = Some((generation, sub));

        let client_for_etag = client.clone();
        spawn(async move {
            spawn_etag_qtag_subscriptions(client_for_etag, my_pubkey, generation).await;
        });

        // Stopped/superseded while the awaits above were in flight: the stop
        // could not see this arm yet — close it ourselves.
        if !realtime_generation_is_live(generation) {
            retire_realtime_subscriptions(Some(generation)).await;
            return;
        }

        // Wait for the stream to end OR the re-arm interval, whichever first.
        let deadline = crate::platform::timer::sleep(interval).fuse();
        let ended = end_rx.fuse();
        futures::pin_mut!(deadline, ended);
        futures::select! {
            _ = ended => log::info!(
                "Notification listener ended (generation {generation})"
            ),
            _ = deadline => log::debug!(
                "Notification re-arm interval elapsed (generation {generation})"
            ),
        };

        retire_realtime_subscriptions(Some(generation)).await;
        if !should_rearm(
            REALTIME_STOPPED.load(Ordering::SeqCst),
            auth_store::is_authenticated(),
            REALTIME_GENERATION.load(Ordering::SeqCst) != generation,
        ) {
            log::info!("Notification subscription not re-armed (stopped, logged out or superseded)");
            return;
        }
    }
}

/// Stop real-time notification subscription
///
/// Invalidates the live subscription synchronously — before any await — so
/// a re-entrant `start_realtime_subscription` during the shutdown awaits
/// below never sees a stale id (it used to be cleared only after them).
pub async fn stop_realtime_subscription() {
    REALTIME_STOPPED.store(true, Ordering::SeqCst);
    REALTIME_GENERATION.fetch_add(1, Ordering::SeqCst);
    *SUBSCRIPTION_ID.write() = None;
    let guard = OBSERVE_BADGE_GUARD.write().take();
    retire_realtime_subscriptions(None).await;
    if let Some(guard) = guard {
        log::info!("Stopping observe-based notification badge");
        guard.shutdown().await;
    }
}

/// Split own note ids into at most [`ETAG_QTAG_MAX_SUBSCRIPTIONS`] chunks of
/// at least [`ETAG_QTAG_IDS_PER_FILTER`] ids each — more ids make for wider
/// filters, never for more REQs.
fn etag_qtag_chunks(ids: &[EventId]) -> Vec<&[EventId]> {
    if ids.is_empty() {
        return Vec::new();
    }
    let chunk_size = ids
        .len()
        .div_ceil(ETAG_QTAG_MAX_SUBSCRIPTIONS)
        .max(ETAG_QTAG_IDS_PER_FILTER);
    ids.chunks(chunk_size).collect()
}

/// The OR'd filter pair for one e/q-tag REQ: replies (`#e`) and quotes (`#q`)
/// to `ids` since `since`. Two filters, because NIP-01 ANDs the fields of a
/// single filter — one filter with both tags would only match notes that
/// are a reply AND a quote of the same set.
fn etag_qtag_filters(ids: &[EventId], since: nostr::types::time::Timestamp) -> Vec<Filter> {
    vec![
        Filter::new()
            .kind(Kind::TextNote)
            .events(ids.iter().copied())
            .since(since)
            .limit(ETAG_QTAG_FILTER_LIMIT),
        Filter::new()
            .kind(Kind::TextNote)
            .custom_tags(
                SingleLetterTag::LOWERCASE_Q,
                ids.iter().map(|id| id.to_hex()),
            )
            .since(since)
            .limit(ETAG_QTAG_FILTER_LIMIT),
    ]
}

/// Issue the e/q-tag helper subscriptions for replies to and quotes of
/// `my_pubkey`'s recent notes, tracked under `generation`.
///
/// Consolidated: replies and quotes are OR'd as two filters of ONE REQ, and
/// own ids are packed into at most [`ETAG_QTAG_MAX_SUBSCRIPTIONS`] tracked
/// REQs that `stop`/the next re-arm close. Previously this issued up to 20
/// untracked, auto-closing REQs (ids chunked by 50, one per tag kind) that
/// nothing could unsubscribe.
async fn spawn_etag_qtag_subscriptions(
    client: std::sync::Arc<nostr_sdk::client::Client>,
    my_pubkey: PublicKey,
    generation: u64,
) {
    let my_event_ids: Vec<EventId> = {
        let filter = Filter::new()
            .author(my_pubkey)
            .kinds(vec![Kind::TextNote, Kind::Custom(20), Kind::LongFormTextNote])
            .limit(500);
        match crate::stores::nostr_client::fetch_with_client(
            &client,
            crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
            crate::stores::nostr_client::FetchProfile::Ui,
        )
        .await
        {
            Ok(events) => events.into_iter().map(|e| e.id).collect(),
            Err(e) => {
                log::warn!("Failed to fetch own event IDs for e-tag/q-tag subscriptions: {}", e);
                return;
            }
        }
    };

    if my_event_ids.is_empty() {
        return;
    }
    // Stopped/superseded while the lookup was in flight.
    if !realtime_generation_is_live(generation) {
        return;
    }

    let since = nostr::types::time::Timestamp::from(realtime_since(
        crate::platform::timestamp::now_secs(),
        get_checked_at(),
    ));
    let chunks = etag_qtag_chunks(&my_event_ids);
    let mut issued = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        match subscription_manager::subscribe_tracked(
            client.clone(),
            etag_qtag_filters(chunk, since),
            None,
        )
        .await
        {
            Ok(guard) => issued.push(guard),
            Err(e) => log::debug!("Failed to subscribe for e-tag/q-tag events: {}", e),
        }
    }

    // The stop/supersede may have landed during the REQs above, before the
    // guards were published: close them again rather than leak them.
    if !realtime_generation_is_live(generation) {
        for guard in issued {
            guard.shutdown().await;
        }
        return;
    }

    let count = issued.len();
    ETAG_QTAG_SUBS
        .write()
        .extend(issued.into_iter().map(|guard| (generation, guard)));
    log::info!(
        "Started {count} e/q-tag subscription(s) for {} own events",
        my_event_ids.len()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[allow(unused_imports)] // used by the runtime-backed tests only
    use dioxus::prelude::*;
    use dioxus::signals::ReadableExt;

    fn ids(n: usize) -> Vec<EventId> {
        (0..n)
            .map(|i| EventId::from_hex(&format!("{i:064x}")).expect("64 hex chars"))
            .collect()
    }

    #[test]
    fn rearm_only_for_a_live_signed_in_session() {
        assert!(
            should_rearm(false, true, false),
            "interval elapsed on a live session"
        );
        assert!(!should_rearm(true, true, false), "a deliberate stop wins");
        assert!(!should_rearm(false, false, false), "logged out");
        assert!(
            !should_rearm(false, true, true),
            "superseded: the newer arm owns the REQ"
        );
        assert!(!should_rearm(true, false, true));
    }

    #[test]
    fn since_never_repulls_more_than_the_initial_arm() {
        const DAY: u64 = 86400;
        // Fresh install (never checked): the 7-day lookback floor.
        assert_eq!(realtime_since(100 * DAY, 0), 93 * DAY);
        // Checked recently: the pointer wins over the floor.
        assert_eq!(realtime_since(100 * DAY, (99 * DAY) as i64), 99 * DAY);
        // Checked long ago: the floor wins (bounded backfill).
        assert_eq!(realtime_since(100 * DAY, (10 * DAY) as i64), 93 * DAY);
        // A corrupt negative pointer is treated as 0.
        assert_eq!(realtime_since(100 * DAY, -5), 93 * DAY);
        // Clock earlier than the lookback: no underflow.
        assert_eq!(realtime_since(DAY, 0), 0);
    }

    #[test]
    fn etag_qtag_reqs_are_capped_at_five_and_pack_ids() {
        // 500 own ids (the lookup cap): exactly 5 REQs of 100 ids — the old
        // scheme issued 20 for the same list.
        let five_hundred = ids(500);
        let chunks = etag_qtag_chunks(&five_hundred);
        assert_eq!(chunks.len(), 5);
        assert!(chunks.iter().all(|c| c.len() == 100));
        // A handful of notes: a single REQ.
        let seven = ids(7);
        let chunks = etag_qtag_chunks(&seven);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].len(), 7);
        // Over the cap: wider filters, still never more than 5 REQs.
        let over_cap = ids(1001);
        let chunks = etag_qtag_chunks(&over_cap);
        assert_eq!(chunks.len(), 5);
        // Every id is covered, in 5 REQs of ~201 (the last is the remainder).
        assert_eq!(chunks.iter().map(|c| c.len()).sum::<usize>(), 1001);
        assert!(chunks.iter().all(|c| c.len() <= 201));
        // Nothing to watch: no REQ at all.
        assert!(etag_qtag_chunks(&[]).is_empty());
    }

    #[test]
    fn etag_qtag_filters_or_replies_and_quotes_instead_of_anding() {
        let ids = ids(3);
        let since = nostr::types::time::Timestamp::from(1_700_000_000_u64);
        let filters = etag_qtag_filters(&ids, since);
        assert_eq!(filters.len(), 2, "replies OR quotes = two OR'd filters in one REQ");

        // Replies: the `#e` set carries the ids and there is no `#q` constraint.
        let replies = &filters[0];
        let e = replies
            .generic_tags
            .get(&SingleLetterTag::LOWERCASE_E)
            .expect("#e");
        assert_eq!(e.len(), 3);
        assert!(e.contains(&ids[0].to_hex()));
        assert!(!replies.generic_tags.contains_key(&SingleLetterTag::LOWERCASE_Q));

        // Quotes: the `#q` set carries the ids and there is no `#e` constraint.
        let quotes = &filters[1];
        let q = quotes
            .generic_tags
            .get(&SingleLetterTag::LOWERCASE_Q)
            .expect("#q");
        assert_eq!(q.len(), 3);
        assert!(q.contains(&ids[2].to_hex()));
        assert!(!quotes.generic_tags.contains_key(&SingleLetterTag::LOWERCASE_E));

        for f in &filters {
            assert_eq!(f.kinds.as_ref().map(|k| k.contains(&Kind::TextNote)), Some(true));
            assert_eq!(f.since, Some(since));
            assert_eq!(f.limit, Some(ETAG_QTAG_FILTER_LIMIT));
        }
    }

    /// Generation-tagged ownership: a superseded loop only ever takes its
    /// own helpers; `stop` (None) takes all of them. Dropping the guards
    /// spawns their cleanup tasks, which needs a Dioxus runtime AND a live
    /// scope on this thread (same harness as `stores/social/dms.rs`).
    #[test]
    fn helpers_are_taken_only_by_their_owner_or_a_stop() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        vdom.runtime().in_scope(dioxus_core::ScopeId::ROOT, || {
            let client = Arc::new(nostr_sdk::client::Client::default());
            let guard = |name: &str| {
                crate::stores::subscription_manager::SpawnedSubscription::track(
                    client.clone(),
                    SubscriptionId::new(name),
                )
            };
            ETAG_QTAG_SUBS.write().clear();
            ETAG_QTAG_SUBS
                .write()
                .extend([(1, guard("a")), (1, guard("b")), (2, guard("c"))]);

            let taken = take_etag_qtag_subscriptions(Some(1));
            assert_eq!(taken.len(), 2);
            assert_eq!(taken[0].sub_id(), &SubscriptionId::new("a"));
            assert_eq!(taken[1].sub_id(), &SubscriptionId::new("b"));
            {
                let kept = ETAG_QTAG_SUBS.read();
                assert_eq!(kept.len(), 1);
                assert_eq!(kept[0].0, 2);
            }
            assert!(take_etag_qtag_subscriptions(Some(3)).is_empty());
            assert_eq!(take_etag_qtag_subscriptions(None).len(), 1);
            assert!(ETAG_QTAG_SUBS.read().is_empty());
        });
    }

    /// The live-subscription slot follows the same ownership rule, and the
    /// published id is only cleared by the arm that published it.
    #[test]
    fn live_slot_and_published_id_follow_ownership() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        vdom.runtime().in_scope(dioxus_core::ScopeId::ROOT, || {
            let client = Arc::new(nostr_sdk::client::Client::default());
            let sub = crate::stores::subscription_manager::SpawnedSubscription::track(
                client,
                SubscriptionId::new("live"),
            );
            *REALTIME_SUB.write() = Some((7, sub));
            *SUBSCRIPTION_ID.write() = Some(SubscriptionId::new("live"));

            // Another generation's cleanup leaves both alone.
            assert!(take_realtime_sub(Some(6)).is_none());
            assert!(REALTIME_SUB.read().is_some());
            clear_published_subscription_id(&SubscriptionId::new("other"));
            assert_eq!(*SUBSCRIPTION_ID.read(), Some(SubscriptionId::new("live")));

            // The owner's cleanup takes the slot and clears its own id.
            let taken = take_realtime_sub(Some(7)).expect("owner takes its own");
            assert_eq!(taken.sub_id(), &SubscriptionId::new("live"));
            assert!(REALTIME_SUB.read().is_none());
            clear_published_subscription_id(taken.sub_id());
            assert_eq!(*SUBSCRIPTION_ID.read(), None);
        });
    }
}
