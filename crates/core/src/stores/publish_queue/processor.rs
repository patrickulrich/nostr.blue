use super::persistence;
use super::types::{
    PublishQueueStoreStoreExt, QueueEventStatus, QueueEventType, QueuedEvent, RelayPublishOutcome,
};
use super::PUBLISH_QUEUE;
use dioxus::prelude::*;

static PROCESSOR_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PROCESSOR_RUNNING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

static PROCESSING_LOCK: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

static QUEUE_NOTIFY: std::sync::LazyLock<tokio::sync::Notify> =
    std::sync::LazyLock::new(tokio::sync::Notify::new);

/// Broadcast notifier waking `enqueue_and_await` and `drain_before_shutdown`
/// immediately whenever any queued event transitions status or a processing
/// pass finishes — replacing 150ms/200ms poll loops.
static QUEUE_STATE_NOTIFY: std::sync::LazyLock<tokio::sync::Notify> =
    std::sync::LazyLock::new(tokio::sync::Notify::new);

/// Wake the event-driven publish queue processor immediately (called on
/// enqueue, retry reset, or when network connectivity returns).
pub fn notify_queue() {
    QUEUE_NOTIFY.notify_one();
}

/// Wake waiters observing queue item state transitions.
pub(super) fn notify_queue_state_changed() {
    QUEUE_STATE_NOTIFY.notify_waiters();
}

/// Access the state-change notifier for `enqueue_and_await` / `drain_before_shutdown`.
pub(super) fn queue_state_notify() -> &'static tokio::sync::Notify {
    &QUEUE_STATE_NOTIFY
}

const PROCESSING_TIMEOUT_SECS: u64 = 120;
const SEND_TIMEOUT_SECS: u64 = 20;
const IDLE_WATCHDOG_MS: u32 = 30_000;
const MAX_BACKOFF_SECS: u64 = 120;

/// Exponential retry backoff in seconds (`2^retry * 2s`, capped at 120s).
fn retry_backoff_secs(retry_count: u32) -> u64 {
    if retry_count == 0 {
        return 0;
    }
    let shift = retry_count.saturating_sub(1).min(6);
    (2u64 << shift).min(MAX_BACKOFF_SECS)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PublishFailureKind {
    /// Relay already stores this event (`duplicate:`). Treat as delivered.
    Duplicate,
    /// Permanent rejection (`invalid:`, `blocked:`, `pow:`, `restricted:`).
    Permanent,
    /// Rate-limited (`rate-limited:`). Stamp cooldown + backoff.
    RateLimited,
    /// Transient failure (`auth-required:`, `error:`, timeout, disconnect).
    Transient,
}

fn classify_publish_error(error: &str) -> PublishFailureKind {
    use nostr::message::relay::MachineReadablePrefix;
    let trimmed = error.trim();
    match MachineReadablePrefix::parse(trimmed) {
        Some(MachineReadablePrefix::Duplicate) => PublishFailureKind::Duplicate,
        Some(
            MachineReadablePrefix::Invalid
            | MachineReadablePrefix::Blocked
            | MachineReadablePrefix::Pow
            | MachineReadablePrefix::Restricted,
        ) => PublishFailureKind::Permanent,
        Some(MachineReadablePrefix::RateLimited) => PublishFailureKind::RateLimited,
        _ => {
            let lower = trimmed.to_ascii_lowercase();
            if lower.contains("duplicate:") {
                PublishFailureKind::Duplicate
            } else if lower.contains("rate-limited:") {
                PublishFailureKind::RateLimited
            } else if lower.contains("invalid:")
                || lower.contains("blocked:")
                || lower.contains("pow:")
                || lower.contains("restricted:")
            {
                PublishFailureKind::Permanent
            } else {
                PublishFailureKind::Transient
            }
        }
    }
}

/// Returns the number of queued events that are currently `Publishing` or
/// `Pending` and immediately due for dispatch (i.e. NOT waiting in future retry
/// backoff). Used by `drain_before_shutdown` so logout never spins waiting out
/// a multi-second backoff timer.
pub(super) fn due_pending_count() -> usize {
    let now = crate::platform::timestamp::now_secs();
    let queue = PUBLISH_QUEUE.resolve();
    let events_sig = queue.events();
    let events = events_sig.read();
    events
        .iter()
        .filter(|e| match e.status {
            QueueEventStatus::Publishing => true,
            QueueEventStatus::Pending => match e.last_retry_at {
                Some(last) if e.retry_count > 0 => {
                    now >= last.saturating_add(retry_backoff_secs(e.retry_count))
                }
                _ => true,
            },
            _ => false,
        })
        .count()
}

/// Milliseconds until the earliest pending item becomes eligible for dispatch,
/// or `IDLE_WATCHDOG_MS` if no items are pending.
fn next_wakeup_delay_ms() -> u32 {
    let now = crate::platform::timestamp::now_secs();
    let queue = PUBLISH_QUEUE.resolve();
    let events_sig = queue.events();
    let events = events_sig.read();
    let mut min_wait_secs: Option<u64> = None;
    for e in events.iter() {
        if !matches!(e.status, QueueEventStatus::Pending) {
            continue;
        }
        let wait = match e.last_retry_at {
            Some(last) if e.retry_count > 0 => {
                let due = last.saturating_add(retry_backoff_secs(e.retry_count));
                due.saturating_sub(now)
            }
            _ => 0,
        };
        min_wait_secs = Some(min_wait_secs.map_or(wait, |cur| cur.min(wait)));
    }
    match min_wait_secs {
        Some(0) => 250,
        Some(secs) => (secs.saturating_mul(1000)).min(u64::from(IDLE_WATCHDOG_MS)) as u32,
        None => IDLE_WATCHDOG_MS,
    }
}
/// Upper bound on the background gossip-propagation pass (inbox/outbox
/// relays plus the SDK's ack waits). The pass is idempotent, so abandoning
/// it after this bound loses nothing the retry path cannot redo.
const GOSSIP_PROPAGATION_TIMEOUT_SECS: u64 = 30;
const MAX_EVENTS_PER_CYCLE: usize = 5;
const STUCK_PUBLISHING_THRESHOLD_SECS: i64 = 60;

/// Routed send with the queue's target-relay logic, factored out of
/// `process_once` so the corruption escalation path can retry with the
/// local-DB save disabled.
///
/// `skip_local_save` turns off the SDK's pre-broadcast
/// `database().save_event()` (`SendEvent::save_into_database(false)`). The
/// SDK runs that save — and propagates its error — BEFORE contacting any
/// relay, so a corrupt local cache would otherwise abort every broadcast
/// despite the relays being perfectly healthy. The local cache is a
/// relay-rehydratable store; the broadcast is the point.
///
/// Returns `Err(String)` on failure or timeout (message is the rendered
/// error, used by the corruption classifier).
/// Events that MUST NEVER fall back to untargeted public WRITE broadcast:
/// - NIP-59 gift wraps (`1059`)
/// - NIP-17 / Mostro v2 direct messages (`14`)
/// - NIP-04 legacy DMs (`4`)
/// - Marmot MLS group messages (`445`)
/// - NIP-37 encrypted drafts (`31234`)
/// - NIP-29 relay-scoped group events carrying an `"h"` tag
///
/// Intentionally excludes NIP-78 (`30078`) because `user_prefs` publishes
/// encrypted app preferences to the user's NIP-65 WRITE relays (`target_relays: None`).
pub(crate) fn is_never_broadcast_publicly(event: &nostr::event::Event) -> bool {
    matches!(
        event.kind,
        nostr::event::Kind::GiftWrap
            | nostr::event::Kind::PrivateDirectMessage
            | nostr::event::Kind::EncryptedDirectMessage
            | nostr::event::Kind::MlsGroupMessage
            | nostr::event::Kind::MlsWelcome
            | nostr::event::Kind::Custom(31234)
    ) || event.tags.iter().any(|t| t.kind() == "h")
}

/// Metadata key allowing a non-private targeted event (e.g. poll vote, GIF, DVM)
/// to fall back to the author's WRITE relays if all hint relays are unreachable.
pub const ALLOW_WRITE_FALLBACK: &str = "allow_write_fallback";
/// Metadata key marking optional best-effort interop events whose terminal failure
/// should abort quietly without surfacing error toasts or failure badges.
pub const BEST_EFFORT_SILENT: &str = "best_effort_silent";

async fn send_routed(
    client: &nostr_sdk::client::Client,
    event: &QueuedEvent,
    event_obj: &nostr::event::Event,
    skip_local_save: bool,
    send_timeout: std::time::Duration,
) -> std::result::Result<nostr_sdk::client::SendEventOutput, String> {
    let never_public = is_never_broadcast_publicly(event_obj);
    let is_protected = event_obj.is_protected();
    let explicitly_strict =
        event.metadata.get(super::STRICT_TARGET).map(String::as_str) == Some("1");
    let allows_fallback = !never_public
        && !is_protected
        && event.metadata.get(ALLOW_WRITE_FALLBACK).map(String::as_str) == Some("1");

    let failed_retry_urls: Vec<nostr::types::url::RelayUrl> = event
        .relay_outcomes
        .iter()
        .filter_map(|(url, outcome)| {
            matches!(outcome, RelayPublishOutcome::Failed(_))
                .then(|| nostr::types::url::RelayUrl::parse(url).ok())
                .flatten()
        })
        .collect();

    // Strict-target: explicit `STRICT_TARGET`, any privacy-sensitive/group event,
    // or any `Some(target_relays)` without `ALLOW_WRITE_FALLBACK`.
    // No WRITE fallback, no broadcast.
    let strict_targets: Option<Vec<nostr::types::url::RelayUrl>> =
        if explicitly_strict || never_public || (event.target_relays.is_some() && !allows_fallback)
        {
            let targets: Vec<nostr::types::url::RelayUrl> = event
                .target_relays
                .as_deref()
                .unwrap_or_default()
                .iter()
                .filter_map(|u| nostr::types::url::RelayUrl::parse(u).ok())
                .collect();
            if targets.is_empty() {
                return Err("Strict-target event has no valid target relay".to_string());
            }
            if !failed_retry_urls.is_empty() {
                let narrowed: Vec<nostr::types::url::RelayUrl> = targets
                    .iter()
                    .filter(|t| failed_retry_urls.contains(t))
                    .cloned()
                    .collect();
                Some(if narrowed.is_empty() { targets } else { narrowed })
            } else {
                Some(targets)
            }
        } else {
            None
        };
    let inner = async {
        let current_write: Vec<nostr::types::url::RelayUrl> = client
            .relays()
            .with_capabilities(nostr_sdk::relay::RelayCapabilities::WRITE)
            .await
            .keys()
            .cloned()
            .collect();
        let mut sender = client.send_event(event_obj);
        let mut ephemeral_guard: Option<crate::stores::relay::coverage::EphemeralGuard> = None;
        if let Some(targets) = &strict_targets {
            let target_strs: Vec<String> = targets.iter().map(|t| t.as_str().to_string()).collect();
            let eph = crate::stores::relay::coverage::connect_ephemeral_relays_for_write_guarded(
                client,
                &target_strs,
            )
            .await;
            let connected_urls: Vec<nostr::types::url::RelayUrl> = eph
                .connected
                .iter()
                .filter_map(|u| nostr::types::url::RelayUrl::parse(u).ok())
                .collect();
            if connected_urls.is_empty() {
                eph.cleanup().await;
                return Err(nostr_sdk::error::Error::other(format!(
                    "No strict-target relays reachable for {}",
                    event.event_id
                )));
            }
            log::info!(
                "[PQ] Strict-target send of {} to {}/{} reachable relays",
                event.event_id,
                connected_urls.len(),
                targets.len()
            );
            sender = sender.to(connected_urls);
            ephemeral_guard = Some(eph);
        } else if !failed_retry_urls.is_empty() {
            // Selective retry (`A6`): target ONLY relays that previously failed
            // without mutating `event.target_relays` (preserving gossip intent).
            let missing_strs: Vec<String> = failed_retry_urls
                .iter()
                .filter(|u| !current_write.contains(u))
                .map(|u| u.as_str().to_string())
                .collect();
            let mut send_urls: Vec<nostr::types::url::RelayUrl> = failed_retry_urls
                .iter()
                .filter(|u| current_write.contains(u))
                .cloned()
                .collect();
            if !missing_strs.is_empty() {
                let eph =
                    crate::stores::relay::coverage::connect_ephemeral_relays_for_write_guarded(
                        client,
                        &missing_strs,
                    )
                    .await;
                for u in &eph.connected {
                    if let Ok(parsed) = nostr::types::url::RelayUrl::parse(u)
                        && !send_urls.contains(&parsed)
                    {
                        send_urls.push(parsed);
                    }
                }
                ephemeral_guard = Some(eph);
            }
            if send_urls.is_empty() {
                if current_write.is_empty() {
                    sender = sender.broadcast();
                } else {
                    sender = sender.to(current_write);
                }
            } else {
                log::info!(
                    "[PQ] Retrying {} on {} previously failed relay(s)",
                    event.event_id,
                    send_urls.len()
                );
                sender = sender.to(send_urls);
            }
        } else if let Some(ref urls) = event.target_relays {
            let parsed_targets: Vec<nostr::types::url::RelayUrl> = urls
                .iter()
                .filter_map(|u| nostr::types::url::RelayUrl::parse(u).ok())
                .collect();
            let missing_strs: Vec<String> = parsed_targets
                .iter()
                .filter(|u| !current_write.contains(u))
                .map(|u| u.as_str().to_string())
                .collect();
            let mut send_urls: Vec<nostr::types::url::RelayUrl> = parsed_targets
                .into_iter()
                .filter(|u| current_write.contains(u))
                .collect();
            if !missing_strs.is_empty() {
                let eph =
                    crate::stores::relay::coverage::connect_ephemeral_relays_for_write_guarded(
                        client,
                        &missing_strs,
                    )
                    .await;
                for u in &eph.connected {
                    if let Ok(parsed) = nostr::types::url::RelayUrl::parse(u)
                        && !send_urls.contains(&parsed)
                    {
                        send_urls.push(parsed);
                    }
                }
                ephemeral_guard = Some(eph);
            }
            if send_urls.is_empty() {
                if current_write.is_empty() {
                    sender = sender.broadcast();
                } else {
                    sender = sender.to(current_write);
                }
            } else {
                sender = sender.to(send_urls);
            }
        } else if current_write.is_empty() {
            if is_protected {
                return Err(nostr_sdk::error::Error::other(format!(
                    "Protected event {} requires at least one configured WRITE relay (gossip fallback disabled per NIP-70)",
                    event.event_id
                )));
            }
            // No WRITE relays: plain send resolves URLs via gossip routing.
            log::warn!(
                "[PQ] No WRITE relays, falling back to gossip path for {}",
                event.event_id
            );
        } else {
            log::debug!(
                "[PQ] Fast-path send to {} WRITE relays for {}",
                current_write.len(),
                event.event_id
            );
            sender = sender.broadcast();
        }
        if skip_local_save {
            sender = sender.save_into_database(false);
        }
        let send_res = sender.ok_timeout(send_timeout).await;
        if let Some(eph) = ephemeral_guard {
            eph.cleanup().await;
        }
        send_res
    };
    match crate::platform::future::with_timeout_ms(inner, (SEND_TIMEOUT_SECS * 1000) as u32).await {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(_) => Err(format!("Send timed out after {}s", SEND_TIMEOUT_SECS)),
    }
}

/// Escalate unrecoverable local-store corruption: queue a cache rebuild at
/// next boot, tell the user, and reload. On web the reload re-runs
/// `initialize_client`, which consumes the recovery flag and deletes both
/// SQLite cache files before opening them (deletion requires a closed
/// database, so it cannot be done in-place mid-session). Native builds
/// surface the notice only — the boot probe rebuilds on next launch.
///
/// R4 review circuit breaker: if the cache-file deletion keeps failing
/// (OPFS quota, a second tab holding the SAH pool handles exclusively),
/// the reload re-opens the still-corrupt store, the persisted publish
/// queue re-escalates, and the app cycles forever — roughly one
/// uninterruptible reload every few seconds. A persisted attempt counter
/// caps the cycle: past MAX_RECOVERY_ATTEMPTS the escalation degrades
/// to a notice (publishes that can skip the local save still succeed via
/// the `skip_local_save` retry; full caching returns on the next launch's
/// boot probe). The counter is reset at boot when the recovery actually
/// succeeded or none is pending.
///
/// Shared escalation path for every corruption-class failure the app can
/// observe: the publish queue (local pre-broadcast save) and the fetch
/// facade's DB-first reads (`nostr_client::fetching`). The relay-ingestion
/// save path lives inside nostr-sdk and is invisible to app code, which is
/// why the boot-time write probe in `nostr_client` is the other half of
/// this ladder.
pub(crate) async fn schedule_corruption_recovery(error: &str) {
    static RECOVERY_SCHEDULED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    if RECOVERY_SCHEDULED
        .swap(true, std::sync::atomic::Ordering::SeqCst)
    {
        return; // already scheduled — don't stack reloads
    }
    log::error!(
        "[PQ] local store corruption is blocking publishes ({}); scheduling cache rebuild",
        error
    );
    #[cfg(target_arch = "wasm32")]
    {
        let attempts = crate::utils::db_corruption::recovery_attempts();
        if attempts >= crate::utils::db_corruption::MAX_RECOVERY_ATTEMPTS {
            log::error!(
                "[PQ] cache-rebuild reload failed {attempts} times (deletion likely blocked) — \
                 degrading to notice-only recovery; publishes continue without local caching"
            );
            super::push_notice(super::PublishNotice::CacheRecoveryDegraded {
                error: error.to_string(),
            });
            return;
        }
        crate::utils::db_corruption::set_recovery_attempts(attempts + 1);
    }
    super::push_notice(super::PublishNotice::CacheRecovery {
        error: error.to_string(),
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = crate::platform::storage::set_string(
            crate::utils::db_corruption::DB_RECOVERY_FLAG_KEY,
            "1",
        );
        // Let the toast drainer render before the reload tears down the page.
        crate::platform::timer::sleep_ms(2500).await;
        if let Some(window) = web_sys::window() {
            let _ = window.location().reload();
        }
    }
}

struct ProcessingGuard;

impl ProcessingGuard {
    fn try_acquire() -> Option<Self> {
        use std::sync::atomic::Ordering;
        PROCESSING_LOCK
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for ProcessingGuard {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        PROCESSING_LOCK.store(false, Ordering::SeqCst);
        notify_queue_state_changed();
        log::debug!("ProcessingGuard dropped, lock released");
    }
}

pub fn start_publish_queue_processor() {
    use std::sync::atomic::Ordering;
    if PROCESSOR_RUNNING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        log::debug!("Publish queue processor already running");
        return;
    }
    let my_gen = PROCESSOR_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    // Event-driven loop on every platform: runs a pass immediately, then sleeps
    // until either `notify_queue()` wakes it (on enqueue / connectivity change)
    // or the earliest retry backoff / idle watchdog expires.
    dioxus::core::spawn_forever(async move {
        use futures::FutureExt;
        loop {
            if !PROCESSOR_RUNNING.load(Ordering::SeqCst)
                || PROCESSOR_GEN.load(Ordering::SeqCst) != my_gen
            {
                log::info!("Publish queue processor (gen {my_gen}) stopped");
                break;
            }
            if let Err(e) = process_once_guarded().await {
                log::error!("Publish queue processor error: {}", e);
            }
            if !PROCESSOR_RUNNING.load(Ordering::SeqCst)
                || PROCESSOR_GEN.load(Ordering::SeqCst) != my_gen
            {
                log::info!("Publish queue processor (gen {my_gen}) stopped");
                break;
            }
            let delay_ms = next_wakeup_delay_ms();
            let notified = QUEUE_NOTIFY.notified().fuse();
            let timer = crate::platform::timer::sleep_ms(delay_ms).fuse();
            futures::pin_mut!(notified, timer);
            futures::select! {
                _ = notified => {}
                _ = timer => {}
            }
        }
    });
    log::info!("Started event-driven publish queue processor (gen {my_gen})");
}

pub async fn process_once_guarded() -> Result<(), String> {
    let _guard = match ProcessingGuard::try_acquire() {
        Some(g) => g,
        None => {
            log::debug!("process_once_guarded: already processing, skipping");
            return Ok(());
        }
    };
    log::debug!("process_once_guarded: acquired lock, calling process_once");
    match crate::platform::future::with_timeout_ms(
        process_once(),
        (PROCESSING_TIMEOUT_SECS * 1000) as u32,
    )
    .await
    {
        Ok(result) => result,
        Err(_) => {
            log::error!(
                "[PQ] process_once timed out after {}s",
                PROCESSING_TIMEOUT_SECS
            );
            Err("Processing timed out".to_string())
        }
    }
}

pub async fn process_once() -> Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    recover_stuck_publishing().await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Ok(());
    }

    // Skip network dispatch while offline so retries aren't burned while
    // disconnected; `online_status` calls `notify_queue()` upon reconnect.
    if !*crate::stores::ui::online_status::ONLINE_STATUS.peek() {
        return Ok(());
    }

    let now_secs = crate::platform::timestamp::now_secs();
    let pending: Vec<QueuedEvent> = {
        let queue = PUBLISH_QUEUE.resolve();
        queue
            .events()
            .read()
            .iter()
            .filter(|e| {
                if !matches!(e.status, QueueEventStatus::Pending) {
                    return false;
                }
                if e.retry_count > 0
                    && let Some(last) = e.last_retry_at {
                        let due = last.saturating_add(retry_backoff_secs(e.retry_count));
                        if now_secs < due {
                            return false;
                        }
                    }
                true
            })
            .take(MAX_EVENTS_PER_CYCLE)
            .cloned()
            .collect()
    };
    if pending.is_empty() {
        return Ok(());
    }
    if *crate::stores::nostr_client::HAS_SIGNER.peek() {
        crate::stores::relay::wait_for_user_relays(
            std::time::Duration::from_secs(8),
            "publish_queue::process_once",
        )
        .await;
        if !crate::stores::auth_store::session_current(session_gen) {
            return Ok(());
        }
    }
    log::info!("Processing {} pending publish queue events", pending.len());
    let client = crate::stores::nostr_client::get_client()
        .ok_or("Client not initialized for publish queue")?;
    crate::stores::relay::connection::ensure_relays_ready(&client).await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Ok(());
    }

    let send_timeout = std::time::Duration::from_secs(SEND_TIMEOUT_SECS);
    let cycle_started = universal_time::Instant::now();
    let cycle_budget =
        std::time::Duration::from_secs(PROCESSING_TIMEOUT_SECS.saturating_sub(SEND_TIMEOUT_SECS + 5));

    for event in pending {
        if !crate::stores::auth_store::session_current(session_gen) {
            return Ok(());
        }
        // Mostro protocol commands have a strict 10-second daemon freshness window
        // (`FRESHNESS_SECS`) and are now sent directly with fresh signatures. Abort
        // any legacy persisted `QueueEventType::Mostro` entries older than 10s so
        // app restarts never replay expired protocol DMs.
        if event.event_type == QueueEventType::Mostro
            && crate::platform::timestamp::now_secs().saturating_sub(event.created_at) > 10
        {
            log::info!(
                "[PQ] aborting expired legacy Mostro command {} (>10s old)",
                event.event_id
            );
            set_status(&event.id, QueueEventStatus::Aborted).await;
            continue;
        }
        if cycle_started.elapsed() >= cycle_budget {
            log::debug!(
                "[PQ] cycle budget reached ({:?}); deferring remaining pending events to next wake",
                cycle_budget
            );
            notify_queue();
            break;
        }
        log::debug!("[PQ] setting event {} to Publishing", event.event_id);
        set_status(&event.id, QueueEventStatus::Publishing).await;
        set_metadata(
            &event.id,
            "publishing_since",
            &(crate::platform::timestamp::now_secs() as i64).to_string(),
        )
        .await;
        if !crate::stores::auth_store::session_current(session_gen) {
            return Ok(());
        }

        let event_obj: nostr::event::Event = match serde_json::from_str(&event.event_json) {
            Ok(e) => e,
            Err(e) => {
                let msg = format!("Failed to deserialize event: {}", e);
                log::error!("{}", msg);
                set_status(&event.id, QueueEventStatus::Failed { error: msg.clone() })
                    .await;
                notify_dm_wrap_outcome(&event, false, Vec::new(), Some(msg.clone()), session_gen);
                notify_marmot_group_send_outcome(&event, false, Some(msg), session_gen);
                continue;
            }
        };

        // Private/group events (NIP-59 gift wraps, NIP-04 DMs, Marmot MLS
        // kind 445, NIP-37 drafts, NIP-29 `h`-tagged events) must never be
        // broadcast to general WRITE relays when queued without explicit targets.
        if is_never_broadcast_publicly(&event_obj)
            && event.target_relays.as_ref().is_none_or(|r| r.is_empty())
        {
            let msg = format!(
                "Private/scoped event (kind {}) queued without target relays; refusing public broadcast",
                event_obj.kind.as_u16()
            );
            log::error!("[PQ] {} ({})", msg, event.event_id);
            set_status(&event.id, QueueEventStatus::Failed { error: msg.clone() }).await;
            notify_dm_wrap_outcome(&event, false, Vec::new(), Some(msg.clone()), session_gen);
            notify_marmot_group_send_outcome(&event, false, Some(msg.clone()), session_gen);
            super::push_notice(super::PublishNotice::Failed {
                label: "Private event".to_string(),
                error: msg,
            });
            continue;
        }

        // E8: Always send with `save_into_database(false)` so an unaccepted or
        // terminally rejected replaceable event never overwrites prior local
        // SQLite/NDB rows before at least one relay returns `OK true`.
        let result = send_routed(&client, &event, &event_obj, true, send_timeout).await;
        if let Err(msg) = &result
            && crate::utils::db_corruption::is_corruption_error(msg)
        {
            schedule_corruption_recovery(msg).await;
        }

        if !crate::stores::auth_store::session_current(session_gen) {
            log::debug!(
                "[PQ] Session changed while publishing {}; skipping post-send queue updates",
                event.event_id
            );
            return Ok(());
        }

        match result {
            Ok(output) => {
                let mut merged_outcomes = event.relay_outcomes.clone();
                let mut any_transient = false;
                let mut attempt_accepted = 0usize;

                for relay in output.success.keys() {
                    merged_outcomes.insert(relay.to_string(), RelayPublishOutcome::Accepted);
                    attempt_accepted += 1;
                }
                for (relay, err) in &output.failed {
                    let kind = classify_publish_error(err);
                    if kind == PublishFailureKind::Duplicate {
                        merged_outcomes.insert(relay.to_string(), RelayPublishOutcome::Accepted);
                        attempt_accepted += 1;
                        log::info!(
                            "Event {} already stored on {} (duplicate OK)",
                            event.event_id,
                            relay
                        );
                    } else {
                        merged_outcomes.insert(
                            relay.to_string(),
                            RelayPublishOutcome::Failed(err.clone()),
                        );
                        if kind == PublishFailureKind::RateLimited {
                            crate::stores::relay::refusal::record_rate_limit(
                                relay,
                                crate::stores::relay::refusal::DEFAULT_RATE_LIMIT_COOLDOWN_MS,
                            );
                            any_transient = true;
                        } else if kind == PublishFailureKind::Transient {
                            any_transient = true;
                        }
                        log::warn!(
                            "Event {} rejected by {}: {}",
                            event.event_id,
                            relay,
                            err
                        );
                    }
                }
                set_relay_outcomes(&event.id, merged_outcomes.clone()).await;

                let accepted_relays: Vec<String> = merged_outcomes
                    .iter()
                    .filter(|(_, outcome)| matches!(outcome, RelayPublishOutcome::Accepted))
                    .map(|(url, _)| url.clone())
                    .collect();
                let failed_relays_count = merged_outcomes
                    .values()
                    .filter(|o| matches!(o, RelayPublishOutcome::Failed(_)))
                    .count();

                // E11: If no relay accepted on this attempt (0/0 or all attempted
                // relays failed), delegate to `handle_failure` so transient
                // failures back off & retry and permanent/exhausted failures
                // preserve prior `PartialFailure` or mark terminal failure.
                if accepted_relays.is_empty() || attempt_accepted == 0 {
                    let first_err = output
                        .failed
                        .values()
                        .next()
                        .cloned()
                        .unwrap_or_else(|| "No relay accepted the event".to_string());
                    let failure_kind = if !any_transient && !output.failed.is_empty() {
                        classify_publish_error(&first_err)
                    } else {
                        PublishFailureKind::Transient
                    };
                    handle_failure(&event, &first_err, failure_kind, session_gen).await;
                } else {
                    // E8: Persist locally ONLY after at least one relay returned OK.
                    if let Err(db_err) = client.database().save_event(&event_obj).await {
                        let msg = db_err.to_string();
                        log::warn!(
                            "[PQ] Post-OK local DB save failed for {}: {}",
                            event.event_id,
                            msg
                        );
                        if crate::utils::db_corruption::is_corruption_error(&msg) {
                            schedule_corruption_recovery(&msg).await;
                        }
                    }
                    let is_partial = failed_relays_count > 0;
                    if is_partial {
                        log::warn!(
                            "Event {} partial: {}/{} relays accepted",
                            event.event_id,
                            accepted_relays.len(),
                            accepted_relays.len() + failed_relays_count
                        );
                    } else {
                        log::info!(
                            "Event {} published to {} relays",
                            event.event_id,
                            accepted_relays.len()
                        );
                    }

                    let succeeded_write_relays: std::collections::HashSet<String> = accepted_relays
                        .iter()
                        .map(|u| crate::utils::relay::normalize_known_relay_url(u))
                        .collect();
                    let needs_gossip =
                        event.target_relays.is_none() && should_gossip_propagate(&event_obj);

                    let final_status = if is_partial {
                        QueueEventStatus::PartialFailure
                    } else {
                        QueueEventStatus::Success
                    };
                    set_status(&event.id, final_status).await;
                    crate::stores::event_cache::enqueue_ingested_event(event_obj.clone());
                    notify_dm_wrap_outcome(&event, true, accepted_relays, None, session_gen);
                    notify_marmot_group_send_outcome(&event, true, None, session_gen);

                    if needs_gossip {
                        log::info!(
                            "[PQ] Event {} qualifies for background gossip propagation",
                            event.event_id
                        );
                        set_metadata(&event.id, "gossip_propagation", "pending").await;
                        let auto_remove_ts = crate::platform::timestamp::now_secs() as i64 + 600;
                        set_metadata(
                            &event.id,
                            "auto_remove_after",
                            &auto_remove_ts.to_string(),
                        )
                        .await;
                        spawn_gossip_task(
                            event_obj,
                            event.id.clone(),
                            succeeded_write_relays,
                            session_gen,
                        );
                    } else {
                        set_metadata(&event.id, "gossip_propagation", "skipped").await;
                        // Give partial failures a 10-minute TTL so users can
                        // inspect or retry failed relays without leaking entries.
                        schedule_auto_remove(&event.id, if is_partial { 600 } else { 30 });
                    }
                }
            }
            Err(msg) => {
                log::error!("Event {} send_event failed: {}", event.event_id, msg);
                let kind = classify_publish_error(&msg);
                handle_failure(&event, &msg, kind, session_gen).await;
            }
        }
    }
    Ok(())
}

async fn recover_stuck_publishing() {
    let stuck_ids: Vec<String> = {
        let queue = PUBLISH_QUEUE.resolve();
        let now_ts = crate::platform::timestamp::now_secs() as i64;
        queue
            .events()
            .read()
            .iter()
            .filter(|e| {
                if !matches!(e.status, QueueEventStatus::Publishing) {
                    return false;
                }
                e.metadata
                    .get("publishing_since")
                    .and_then(|s| s.parse::<i64>().ok())
                    .map(|since| now_ts - since > STUCK_PUBLISHING_THRESHOLD_SECS)
                    .unwrap_or(true)
            })
            .map(|e| e.id.clone())
            .collect()
    };
    for id in stuck_ids {
        log::warn!(
            "[PQ] Resetting stuck Publishing event to Pending: {}",
            id
        );
        set_status(&id, QueueEventStatus::Pending).await;
    }
}

/// Kind-aware gossip routing predicate: determines whether an event carrying
/// `p` tags should be gossip-propagated to tagged users' NIP-65 inbox relays.
///
/// Personal lists, preferences, drafts, wallet/private events, NIP-70
/// protected (`["-"]`) events, and NIP-29 group-scoped (`h`-tag) events
/// MUST NEVER be broadcast to tagged users' inbox relays.
fn should_gossip_propagate(event: &nostr::event::Event) -> bool {
    // NIP-70 protected events belong strictly on relays chosen by the author.
    if event.is_protected() {
        return false;
    }
    if event.tags.public_keys().next().is_none() {
        return false;
    }
    // NIP-29 group-scoped events belong only on their host group relay.
    if event.tags.iter().any(|t| t.kind() == "h") {
        return false;
    }
    match event.kind.as_u16() {
        // Contacts, mute lists, pin lists, relay lists, bookmarks, private storage
        3 | 10_000 | 10_001 | 10_002 | 10_003 | 10_004 | 10_005 | 10_006 | 10_007 | 10_009
        | 10_012 | 10_013 | 10_015 | 10_019 | 10_030 | 10_050 | 10_051 | 10_063 | 10_086
        | 10_087 | 10_088 | 10_089 | 30_000..=30_005 | 30_078 | 30_443 | 31_234 => false,
        // Private DMs / gift wraps / seals / Cashu wallet & tokens / MLS
        4 | 13 | 443 | 444 | 445 | 1_059 | 7_375 | 7_376 | 17_375 => false,
        _ => true,
    }
}

/// One task on every platform, and one that outlives the scope that
/// queued the event and reports a panic instead of losing it.
fn spawn_gossip_task(
    event_obj: nostr::event::Event,
    queue_id: String,
    already_succeeded: std::collections::HashSet<String>,
    session_gen: u64,
) {
    crate::platform::spawn::spawn_forever_catch_unwind(
        "publish queue gossip propagation",
        async move {
            propagate_via_gossip(&event_obj, &queue_id, &already_succeeded, session_gen).await;
        },
    );
}

async fn propagate_via_gossip(
    event_obj: &nostr::event::Event,
    queue_id: &str,
    already_succeeded: &std::collections::HashSet<String>,
    session_gen: u64,
) {
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    let client = match crate::stores::nostr_client::get_client() {
        Some(c) => c,
        None => {
            log::warn!(
                "[PQ] Gossip propagation: client not available for {}",
                queue_id
            );
            set_metadata(queue_id, "gossip_propagation", "done").await;
            set_metadata(queue_id, "gossip_error", "client unavailable").await;
            schedule_auto_remove(queue_id, auto_remove_delay_for(queue_id));
            return;
        }
    };

    log::info!(
        "[PQ] Starting gossip propagation for event {}",
        event_obj.id.to_hex()
    );

    // Combine explicit outbox/hint targets (`plan_publish_relays`) while
    // excluding relays that already accepted the event during the primary write pass.
    let planned_urls: Vec<String> =
        crate::stores::relay::hints::plan_publish_relays(&client, event_obj)
            .await
            .into_iter()
            .filter(|u| {
                let norm = crate::utils::relay::normalize_known_relay_url(u);
                !already_succeeded.contains(&norm)
            })
            .collect();
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    if planned_urls.is_empty() {
        log::debug!(
            "[PQ] Gossip propagation for {}: all planned relays already succeeded",
            event_obj.id.to_hex()
        );
        set_metadata(queue_id, "gossip_propagation", "done").await;
        schedule_auto_remove(queue_id, auto_remove_delay_for(queue_id));
        return;
    }
    let ephemeral =
        crate::stores::relay::coverage::connect_ephemeral_relays_for_write_guarded(
            &client,
            &planned_urls,
        )
        .await;
    if !crate::stores::auth_store::session_current(session_gen) {
        ephemeral.cleanup().await;
        return;
    }
    let propagated = crate::platform::future::with_timeout_ms(
        async {
            let all_relays = client.relays().all().await;
            let targets: Vec<nostr::types::url::RelayUrl> = ephemeral
                .connected
                .iter()
                .filter(|u| {
                    let norm = crate::utils::relay::normalize_known_relay_url(u);
                    !already_succeeded.contains(&norm)
                })
                .filter_map(|u| nostr::types::url::RelayUrl::parse(u).ok())
                .filter(|u| !crate::stores::relay::refusal::is_rate_limited(u))
                .filter(|u| {
                    all_relays
                        .get(u)
                        .is_some_and(|r| r.capabilities().load().can_write())
                })
                .collect();
            if targets.is_empty() {
                return Ok(None);
            }
            client
                .send_event(event_obj)
                .to(targets)
                .save_into_database(false)
                .await
                .map(Some)
        },
        (GOSSIP_PROPAGATION_TIMEOUT_SECS * 1000) as u32,
    )
    .await;
    ephemeral.cleanup().await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    let output = match propagated {
        Ok(Ok(Some(output))) => output,
        Ok(Ok(None)) => {
            set_metadata(queue_id, "gossip_propagation", "done").await;
            schedule_auto_remove(queue_id, auto_remove_delay_for(queue_id));
            return;
        }
        Ok(Err(e)) => {
            log::warn!(
                "[PQ] Gossip propagation failed for {}: {}",
                event_obj.id.to_hex(),
                e
            );
            set_metadata(queue_id, "gossip_propagation", "done").await;
            set_metadata(queue_id, "gossip_fail_count", "all").await;
            set_metadata(queue_id, "gossip_error", &e.to_string()).await;
            schedule_auto_remove(queue_id, auto_remove_delay_for(queue_id));
            return;
        }
        Err(_) => {
            log::warn!(
                "[PQ] Gossip propagation timed out after {}s for {}",
                GOSSIP_PROPAGATION_TIMEOUT_SECS,
                event_obj.id.to_hex()
            );
            set_metadata(queue_id, "gossip_propagation", "done").await;
            set_metadata(queue_id, "gossip_fail_count", "all").await;
            set_metadata(queue_id, "gossip_error", "timed out").await;
            schedule_auto_remove(queue_id, auto_remove_delay_for(queue_id));
            return;
        }
    };
    let success_urls: Vec<String> = output
        .success
        .keys()
        .map(|u| u.to_string())
        .collect();
    let fail_count = output.failed.len();
    log::info!(
        "[PQ] Gossip propagation complete for {}: {}/{} relays succeeded",
        event_obj.id.to_hex(),
        output.success.len(),
        output.success.len() + fail_count
    );
    set_metadata(queue_id, "gossip_propagation", "done").await;
    set_metadata(queue_id, "gossip_success_relays", &success_urls.join(",")).await;
    set_metadata(queue_id, "gossip_fail_count", &fail_count.to_string()).await;

    schedule_auto_remove(queue_id, auto_remove_delay_for(queue_id));
}

pub fn resume_gossip_propagation() {
    let session_gen = crate::stores::auth_store::session_generation();
    crate::platform::spawn::spawn_forever_catch_unwind("publish_queue_resume_gossip", async move {
        if !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        let events: Vec<QueuedEvent> = {
            let queue = PUBLISH_QUEUE.resolve();
            queue
                .events()
                .read()
                .iter()
                .filter(|e| {
                    matches!(
                        e.status,
                        QueueEventStatus::Success | QueueEventStatus::PartialFailure
                    )
                })
                .cloned()
                .collect()
        };

        let now_ts = crate::platform::timestamp::now_secs() as i64;

        for event in events {
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            let gossip_state = event
                .metadata
                .get("gossip_propagation")
                .cloned()
                .unwrap_or_default();

            match gossip_state.as_str() {
                "pending" => {
                    let event_obj: nostr::event::Event =
                        match serde_json::from_str(&event.event_json) {
                            Ok(e) => e,
                            Err(_) => {
                                log::warn!(
                                    "[PQ] Resume gossip: failed to deserialize event {}",
                                    event.event_id
                                );
                                deque(&event.id).await;
                                continue;
                            }
                        };

                    if should_gossip_propagate(&event_obj) {
                        log::info!(
                            "[PQ] Resuming gossip propagation for event {}",
                            event.event_id
                        );
                        spawn_gossip_task(
                            event_obj,
                            event.id.clone(),
                            std::collections::HashSet::new(),
                            session_gen,
                        );
                    } else {
                        set_metadata(&event.id, "gossip_propagation", "skipped").await;
                        schedule_auto_remove(&event.id, auto_remove_delay_for(&event.id));
                    }
                }
                "done" | "skipped" => {
                    let remaining_delay = if let Some(ts_str) = event.metadata.get("auto_remove_after")
                        && let Ok(ts) = ts_str.parse::<i64>()
                    {
                        if now_ts >= ts {
                            deque(&event.id).await;
                            continue;
                        }
                        (ts - now_ts) as u64
                    } else {
                        auto_remove_delay_for(&event.id)
                    };
                    schedule_auto_remove(&event.id, remaining_delay);
                }
                _ => {
                    deque(&event.id).await;
                }
            }
        }
    });
}

async fn handle_failure(
    event: &QueuedEvent,
    error: &str,
    kind: PublishFailureKind,
    session_gen: u64,
) {
    let has_prior_accepted = event
        .relay_outcomes
        .values()
        .any(|o| matches!(o, RelayPublishOutcome::Accepted));
    if kind == PublishFailureKind::Duplicate {
        set_status(&event.id, QueueEventStatus::Success).await;
        notify_dm_wrap_outcome(event, true, Vec::new(), None, session_gen);
        notify_marmot_group_send_outcome(event, true, None, session_gen);
        schedule_auto_remove(&event.id, 30);
        return;
    }
    let best_effort_silent = event
        .metadata
        .get(BEST_EFFORT_SILENT)
        .map(String::as_str)
        == Some("1");
    if kind == PublishFailureKind::Permanent {
        if has_prior_accepted {
            log::warn!(
                "Event {} retry permanently rejected on remaining relay(s) ({}); preserving PartialFailure",
                event.event_id,
                error
            );
            set_status(&event.id, QueueEventStatus::PartialFailure).await;
            schedule_auto_remove(&event.id, 600);
            return;
        }
        if best_effort_silent {
            log::debug!(
                "Best-effort silent event {} rejected by relay(s) ({}); aborting quietly",
                event.event_id,
                error
            );
            set_status(&event.id, QueueEventStatus::Aborted).await;
            schedule_auto_remove(&event.id, 5);
            return;
        }
        log::error!(
            "Event {} permanently rejected by relay(s): {}",
            event.event_id,
            error
        );
        crate::stores::replaceable_publish::forget_failed_publish(&event.event_id);
        set_status(
            &event.id,
            QueueEventStatus::Failed {
                error: error.to_string(),
            },
        )
        .await;
        notify_dm_wrap_outcome(event, false, Vec::new(), Some(error.to_string()), session_gen);
        notify_marmot_group_send_outcome(event, false, Some(error.to_string()), session_gen);
        if is_user_facing(&event.event_type) {
            super::push_notice(super::PublishNotice::Failed {
                label: event_type_label(&event.event_type),
                error: error.to_string(),
            });
        }
        return;
    }
    let new_retry = event.retry_count + 1;
    if new_retry >= event.max_retries {
        if has_prior_accepted {
            log::warn!(
                "Event {} retry exhausted on remaining relay(s) ({}); preserving PartialFailure",
                event.event_id,
                error
            );
            set_status(&event.id, QueueEventStatus::PartialFailure).await;
            schedule_auto_remove(&event.id, 600);
            return;
        }
        if best_effort_silent {
            log::debug!(
                "Best-effort silent event {} exhausted retries ({}); aborting quietly",
                event.event_id,
                error
            );
            set_status(&event.id, QueueEventStatus::Aborted).await;
            schedule_auto_remove(&event.id, 5);
            return;
        }
        log::error!(
            "Event {} exceeded max retries ({})",
            event.event_id,
            event.max_retries
        );
        crate::stores::replaceable_publish::forget_failed_publish(&event.event_id);
        set_status(
            &event.id,
            QueueEventStatus::MaxRetriesExceeded {
                error: error.to_string(),
            },
        )
        .await;
        notify_dm_wrap_outcome(event, false, Vec::new(), Some(error.to_string()), session_gen);
        notify_marmot_group_send_outcome(event, false, Some(error.to_string()), session_gen);
        // Enqueue-time success hides relay-side failures from the UI, so a
        // terminal failure of a user-facing action is surfaced as a toast.
        if is_user_facing(&event.event_type) {
            super::push_notice(super::PublishNotice::Failed {
                label: event_type_label(&event.event_type),
                error: error.to_string(),
            });
        }
    } else {
        log::warn!(
            "Event {} publish failed (retry {}/{}, backoff {}s): {}",
            event.event_id,
            new_retry,
            event.max_retries,
            retry_backoff_secs(new_retry),
            error
        );
        let queue = PUBLISH_QUEUE.resolve();
        let mut events = queue.events();
        let mut events_guard = events.write();
        if let Some(queued) = events_guard.iter_mut().find(|e| e.id == event.id) {
            queued.retry_count = new_retry;
            queued.status = QueueEventStatus::Pending;
            queued.last_retry_at = Some(crate::platform::timestamp::now_secs());
            let updated = queued.clone();
            drop(events_guard);
            let _ = persistence::update_queued_event(&updated).await;
        }
    }
}

/// Event types whose publish failures the user should see as toasts —
/// direct social actions whose silent loss is most confusing. Structured
/// flows (Cashu, Mostro, Git hosting, …) report errors through their own UI.
fn is_user_facing(event_type: &QueueEventType) -> bool {
    matches!(
        event_type,
        QueueEventType::Note
            | QueueEventType::Reaction
            | QueueEventType::Repost
            | QueueEventType::DirectMessage
    )
}

/// Human-readable label for a toast about a terminally failed event.
fn event_type_label(event_type: &QueueEventType) -> String {
    match event_type {
        QueueEventType::Note => "Note".to_string(),
        QueueEventType::Reaction => "Reaction".to_string(),
        QueueEventType::Repost => "Repost".to_string(),
        QueueEventType::DirectMessage => "Message".to_string(),
        _ => "Event".to_string(),
    }
}

async fn set_status(id: &str, status: QueueEventStatus) {
    let queue = PUBLISH_QUEUE.resolve();
    let mut events = queue.events();
    let mut events_guard = events.write();
    if let Some(event) = events_guard.iter_mut().find(|e| e.id == id) {
        event.status = status.clone();
        let updated = event.clone();
        drop(events_guard);
        notify_queue_state_changed();
        let _ = persistence::update_queued_event(&updated).await;
    }
}

async fn set_relay_outcomes(
    id: &str,
    outcomes: std::collections::HashMap<String, RelayPublishOutcome>,
) {
    let queue = PUBLISH_QUEUE.resolve();
    let mut events = queue.events();
    let mut events_guard = events.write();
    if let Some(event) = events_guard.iter_mut().find(|e| e.id == id) {
        event.relay_outcomes = outcomes;
        let updated = event.clone();
        drop(events_guard);
        let _ = persistence::update_queued_event(&updated).await;
    }
}

fn notify_dm_wrap_outcome(
    event: &QueuedEvent,
    succeeded: bool,
    accepted_relays: Vec<String>,
    error: Option<String>,
    session_gen: u64,
) {
    let Some(rumor_hex) = event.metadata.get("dm_rumor_id") else {
        return;
    };
    let Ok(rumor_id) = nostr::event::EventId::from_hex(rumor_hex) else {
        return;
    };
    let is_recipient_wrap = event
        .metadata
        .get("dm_wrap_role")
        .map(String::as_str)
        == Some("recipient");
    crate::lifecycle::notify_gift_wrap_outcome(
        rumor_id,
        event.event_id.clone(),
        is_recipient_wrap,
        succeeded,
        accepted_relays,
        error,
        session_gen,
    );
}

fn notify_marmot_group_send_outcome(
    event: &QueuedEvent,
    succeeded: bool,
    error: Option<String>,
    session_gen: u64,
) {
    let (Some(group_id), Some(send_id)) = (
        event.metadata.get("marmot_group_id"),
        event.metadata.get("marmot_send_id"),
    ) else {
        return;
    };
    crate::lifecycle::notify_marmot_group_send_outcome(
        group_id.clone(),
        send_id.clone(),
        succeeded,
        error,
        session_gen,
    );
}

async fn set_metadata(id: &str, key: &str, value: &str) {
    let queue = PUBLISH_QUEUE.resolve();
    let mut events = queue.events();
    let mut events_guard = events.write();
    if let Some(event) = events_guard.iter_mut().find(|e| e.id == id) {
        event.metadata.insert(key.to_string(), value.to_string());
        let updated = event.clone();
        drop(events_guard);
        let _ = persistence::update_queued_event(&updated).await;
    }
}

/// Preserve the 10-minute inspection/retry window for `PartialFailure` entries
/// when background gossip propagation finishes.
fn auto_remove_delay_for(id: &str) -> u64 {
    let queue = PUBLISH_QUEUE.resolve();
    let is_partial = queue
        .events()
        .read()
        .iter()
        .find(|e| e.id == id)
        .is_some_and(|e| matches!(e.status, QueueEventStatus::PartialFailure));
    if is_partial { 600 } else { 30 }
}

fn schedule_auto_remove(id: &str, delay_secs: u64) {
    let id = id.to_string();
    let session_gen = crate::stores::auth_store::session_generation();
    let auto_remove_ts = crate::platform::timestamp::now_secs() as i64 + delay_secs as i64;

    {
        let queue = PUBLISH_QUEUE.resolve();
        let mut events = queue.events();
        let mut events_guard = events.write();
        if let Some(event) = events_guard.iter_mut().find(|e| e.id == id) {
            event.metadata.insert(
                "auto_remove_after".to_string(),
                auto_remove_ts.to_string(),
            );
            let updated = event.clone();
            drop(events_guard);
            crate::platform::spawn::spawn_forever_catch_unwind(
                "publish_queue_auto_remove_persist",
                async move {
                    if !crate::stores::auth_store::session_current(session_gen) {
                        return;
                    }
                    let _ = persistence::update_queued_event(&updated).await;
                },
            );
        }
    }

    crate::platform::spawn::spawn_forever_catch_unwind("publish_queue_auto_remove", async move {
        crate::platform::timer::sleep_ms((delay_secs * 1000) as u32).await;
        if !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        // Re-check before removing: a retried entry that moved back to
        // `Pending`/`Publishing`/`Failed` or had its TTL extended must NEVER
        // be deleted by a stale auto-remove timer.
        let now_ts = crate::platform::timestamp::now_secs() as i64;
        let still_removable = {
            let queue = PUBLISH_QUEUE.resolve();
            queue.events().read().iter().find(|e| e.id == id).is_some_and(|e| {
                let removable_status = matches!(
                    e.status,
                    QueueEventStatus::Success
                        | QueueEventStatus::PartialFailure
                        | QueueEventStatus::Aborted
                );
                let deadline_passed = e
                    .metadata
                    .get("auto_remove_after")
                    .and_then(|s| s.parse::<i64>().ok())
                    .map(|ts| now_ts >= ts)
                    .unwrap_or(true);
                removable_status && deadline_passed
            })
        };
        if still_removable {
            deque(&id).await;
        }
    });
}

pub async fn deque(id: &str) {
    let queue = PUBLISH_QUEUE.resolve();
    queue.events().write().retain(|e| e.id != id);
    let _ = persistence::remove_queued_event(id).await;
}

pub fn stop_processor() {
    use std::sync::atomic::Ordering;
    PROCESSOR_GEN.fetch_add(1, Ordering::SeqCst);
    PROCESSOR_RUNNING.store(false, Ordering::SeqCst);
    notify_queue();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_nip01_machine_readable_prefixes() {
        assert_eq!(
            classify_publish_error("duplicate: already have this event"),
            PublishFailureKind::Duplicate
        );
        assert_eq!(
            classify_publish_error("invalid: bad signature"),
            PublishFailureKind::Permanent
        );
        assert_eq!(
            classify_publish_error("blocked: pubkey banned"),
            PublishFailureKind::Permanent
        );
        assert_eq!(
            classify_publish_error("pow: difficulty 10 is less than 20"),
            PublishFailureKind::Permanent
        );
        assert_eq!(
            classify_publish_error("restricted: members only"),
            PublishFailureKind::Permanent
        );
        assert_eq!(
            classify_publish_error("rate-limited: slow down"),
            PublishFailureKind::RateLimited
        );
        assert_eq!(
            classify_publish_error("auth-required: please auth"),
            PublishFailureKind::Transient
        );
        assert_eq!(
            classify_publish_error("Send timed out after 20s"),
            PublishFailureKind::Transient
        );
    }

    #[test]
    fn exponential_backoff_grows_and_caps() {
        assert_eq!(retry_backoff_secs(0), 0);
        assert_eq!(retry_backoff_secs(1), 2);
        assert_eq!(retry_backoff_secs(2), 4);
        assert_eq!(retry_backoff_secs(3), 8);
        assert_eq!(retry_backoff_secs(4), 16);
        assert_eq!(retry_backoff_secs(10), MAX_BACKOFF_SECS);
    }

    #[test]
    fn should_gossip_propagate_blocks_private_lists_and_nip29_groups() {
        use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
        use nostr::key::Keys;

        let alice = Keys::generate();
        let bob = Keys::generate();

        // Kind 1 with no `p` tags -> no gossip targets.
        let plain_note = EventBuilder::new(Kind::TextNote, "no mentions")
            .finalize(&alice)
            .unwrap();
        assert!(!should_gossip_propagate(&plain_note));

        // Kind 1 mentioning Bob -> SHOULD gossip-propagate.
        let reply_note = EventBuilder::new(Kind::TextNote, "hi bob")
            .tag(Tag::public_key(bob.public_key()))
            .finalize(&alice)
            .unwrap();
        assert!(should_gossip_propagate(&reply_note));

        // NIP-29 group-scoped event (`h` tag) with `p` tag -> MUST NOT gossip-propagate.
        let group_msg = EventBuilder::new(Kind::Custom(9), "group chat")
            .tag(Tag::custom("h", ["my-group"]))
            .tag(Tag::public_key(bob.public_key()))
            .finalize(&alice)
            .unwrap();
        assert!(!should_gossip_propagate(&group_msg));

        // Personal lists, NIP-78 prefs, NIP-37 drafts, private DMs/MLS/Cashu -> MUST NOT propagate.
        for suppressed_kind in [
            3u16, 4, 13, 443, 444, 445, 1_059, 7_375, 10_000, 10_002, 10_050, 10_051, 17_375,
            30_000, 30_078, 30_443, 31_234,
        ] {
            let ev = EventBuilder::new(Kind::from(suppressed_kind), "private")
                .tag(Tag::public_key(bob.public_key()))
                .finalize(&alice)
                .unwrap();
            assert!(
                !should_gossip_propagate(&ev),
                "kind {suppressed_kind} must never gossip-propagate to tagged users' relays"
            );
        }

        // MLS group messages (445) & Welcomes (444) MUST NEVER broadcast publicly.
        let mls_msg = EventBuilder::new(Kind::MlsGroupMessage, "ciphertext")
            .finalize(&alice)
            .unwrap();
        assert!(is_never_broadcast_publicly(&mls_msg));
        let mls_welcome = EventBuilder::new(Kind::MlsWelcome, "welcome")
            .finalize(&alice)
            .unwrap();
        assert!(is_never_broadcast_publicly(&mls_welcome));
    }
}
