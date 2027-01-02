mod persistence;
#[allow(clippy::disallowed_methods)] // DRY wrapper: the publish queue is where events leave (see clippy.toml)
pub mod processor;
pub mod signing;
pub mod types;

use dioxus::prelude::*;
use nostr::prelude::EventId;
use dioxus_stores::GlobalStore;
use std::collections::{HashMap, HashSet};
use types::{PublishQueueStore, PublishQueueStoreStoreExt, QueueEventStatus, QueueEventType, QueuedEvent};

pub static PUBLISH_QUEUE: GlobalStore<PublishQueueStore> =
    Global::new(PublishQueueStore::default);

/// Terminal publish outcomes that must reach the user as toasts.
///
/// Enqueue-time success hides relay-side failures from the UI (the hook
/// returns `Ok` as soon as the event is queued), so terminal failures and
/// cache-recovery events are surfaced through this GlobalSignal. The
/// `PublishNoticeDrainer` component mounted at the app root drains it.
#[derive(Clone, Debug, PartialEq)]
pub enum PublishNotice {
    /// A user-facing event exhausted its publish retries.
    Failed { label: String, error: String },
    /// Local SQLite cache corruption was detected; a rebuild + reload was
    /// scheduled (web) or flagged (native).
    CacheRecovery { error: String },
    /// Signed events that could not be delivered before the session ended
    /// (logout or shutdown). They stay queued for that account and are sent
    /// at the next login.
    Undelivered { count: usize },
    /// Changes made to a list while offline did not survive: another device
    /// published a newer version without them.
    Rebased { count: usize },
    /// Local SQLite cache corruption was detected, but the automatic
    /// rebuild + reload has failed too many times (cache-file deletion is
    /// blocked — e.g. OPFS quota or another tab holding the pool
    /// handles). Recovery is paused until the next app launch; publishing
    /// continues without local caching where the store allows it (R4
    /// review circuit breaker — prevents an uninterruptible reload loop).
    /// WASM-only: the reload (and thus its breaker) only exists there.
    #[cfg(target_arch = "wasm32")]
    CacheRecoveryDegraded { error: String },
}

pub static PUBLISH_NOTICES: GlobalSignal<Vec<PublishNotice>> = Signal::global(Vec::new);

/// Queue a notice for the toast drainer. Bounded so a pathological failure
/// storm can't grow the signal unboundedly if no drainer is mounted.
pub fn push_notice(notice: PublishNotice) {
    let mut queue = PUBLISH_NOTICES.write();
    if queue.len() >= 20 {
        queue.remove(0);
    }
    queue.push(notice);
}

/// Atomically drain all pending notices (used by the drainer component).
pub fn drain_notices() -> Vec<PublishNotice> {
    let drained = PUBLISH_NOTICES.read().clone();
    PUBLISH_NOTICES.write().clear();
    drained
}

/// Serializes the enqueue critical section — the coalescing decision, the
/// in-memory mutation and its persistence — so two concurrent enqueues of
/// the same replaceable event cannot interleave and leave both queued. A
/// tokio mutex rather than a signal guard because persistence is awaited
/// inside; signal guards are taken only for the short synchronous spans.
static ENQUEUE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What an enqueue did, for callers that need the queued entry rather than
/// the event they passed in.
enum EnqueueOutcome {
    /// The event was queued (or was already in the queue) under this id.
    Queued(String),
    /// A newer version of the same replaceable/addressable event is already
    /// queued; nothing was enqueued and that entry's id is returned so
    /// callers await or report the version that will actually be published.
    Superseded(String),
}

/// Same pubkey + kind (and `d` tag for addressable kinds): the candidates a
/// replaceable publish is coalesced against.
fn replaces(existing: &QueuedEvent, incoming: &QueuedEvent, is_addressable: bool) -> bool {
    existing.pubkey == incoming.pubkey
        && existing.kind == incoming.kind
        && (!is_addressable || existing.d_tag == incoming.d_tag)
}

/// Resolve the active account's lowercase hex pubkey, preferring `SIGNER_INFO`
/// (which is populated before `set_signer()` triggers `load_from_storage()`)
/// over `AUTH_STATE` so mid-login / account-switch loads never resolve the
/// outgoing account's pubkey.
fn active_account_pubkey() -> Option<String> {
    crate::stores::signer::SIGNER_INFO
        .peek()
        .as_ref()
        .map(|i| i.public_key.clone())
        .or_else(crate::stores::auth_store::get_pubkey)
        .map(|pk| pk.to_ascii_lowercase())
}

async fn enqueue_inner(
    event: nostr::event::Event,
    event_type: QueueEventType,
    target_relays: Option<Vec<String>>,
    metadata: HashMap<String, String>,
) -> EnqueueOutcome {
    if crate::stores::list_backup_guard::is_guarded_kind(event.kind) {
        crate::stores::list_backup_guard::observe_outbound_event(&event, None);
    }
    let event_id = event.id.to_hex();
    let pubkey = event.pubkey.to_hex();
    let owner_pubkey = active_account_pubkey();
    let event_json = serde_json::to_string(&event).unwrap_or_default();
    let id = uuid::Uuid::new_v4().to_string();
    let created_at = event.created_at.as_secs();
    let is_addressable = event.kind.is_addressable();
    let do_coalesce = event.kind.is_replaceable() || is_addressable;
    let d_tag = event.tags.identifier().map(|s| s.to_string());
    let queued = QueuedEvent {
        id: id.clone(),
        event_json,
        event_type,
        event_id: event_id.clone(),
        pubkey,
        status: QueueEventStatus::Pending,
        target_relays,
        created_at,
        retry_count: 0,
        max_retries: 5,
        last_retry_at: None,
        metadata,
        kind: Some(event.kind),
        d_tag: d_tag.clone(),
        owner_pubkey,
        relay_outcomes: HashMap::new(),
    };

    let _enqueue = ENQUEUE_LOCK.lock().await;

    // Decide and mutate in memory under the signal guard; the persistence
    // the decision implies runs after the guard drops.
    enum Plan {
        AlreadyQueued(String),
        Superseded(String),
        Enqueued { stale_ids: Vec<String> },
    }
    let plan = {
        let queue = PUBLISH_QUEUE.resolve();
        let mut events = queue.events();
        let mut guard = events.write();
        if let Some(existing) = guard.iter().find(|e| e.event_id == event_id) {
            log::debug!("Dedup: event {} already in queue", event_id);
            Plan::AlreadyQueued(existing.id.clone())
        } else if do_coalesce {
            let mut stale_ids = Vec::new();
            let mut superseded_by = None;
            for existing in guard.iter() {
                // Only coalesce against Pending entries — never remove or
                // supersede an entry that is already Publishing, Success, or Failed.
                if !matches!(existing.status, QueueEventStatus::Pending) {
                    continue;
                }
                if !replaces(existing, &queued, is_addressable) {
                    continue;
                }
                // NIP-01 tie-break: higher `created_at` wins; on equal
                // timestamps the lexicographically lowest `event_id` wins.
                if existing.created_at > created_at
                    || (existing.created_at == created_at && existing.event_id < event_id)
                {
                    // A newer (or NIP-01 winning) version is already pending:
                    // the incoming event must not replace it.
                    superseded_by = Some(existing.id.clone());
                    break;
                }
                stale_ids.push(existing.id.clone());
            }
            match superseded_by {
                Some(newer_id) => Plan::Superseded(newer_id),
                None => {
                    let stale = stale_ids.clone();
                    guard.retain(|e| !stale.contains(&e.id));
                    guard.push(queued);
                    if !stale.is_empty() {
                        processor::notify_queue_state_changed();
                    }
                    Plan::Enqueued { stale_ids }
                }
            }
        } else {
            guard.push(queued);
            Plan::Enqueued {
                stale_ids: Vec::new(),
            }
        }
    };

    match plan {
        Plan::AlreadyQueued(queue_id) => EnqueueOutcome::Queued(queue_id),
        Plan::Superseded(newer_id) => {
            log::info!(
                "Event {} superseded by a newer queued version ({}), not enqueued",
                event_id,
                newer_id
            );
            EnqueueOutcome::Superseded(newer_id)
        }
        Plan::Enqueued { stale_ids } => {
            for old_id in &stale_ids {
                let _ = persistence::remove_queued_event(old_id).await;
            }
            let persisted = {
                let binding = PUBLISH_QUEUE.resolve().events();
                let queue_events = binding.read();
                queue_events.iter().find(|e| e.id == id).cloned()
            };
            if let Some(entry) = persisted {
                let _ = persistence::add_queued_event(&entry).await;
            }
            log::debug!("Enqueued event {} (queue id: {})", event_id, id);
            processor::notify_queue();
            EnqueueOutcome::Queued(id)
        }
    }
}

fn kick_processor() {
    crate::platform::spawn::spawn_forever_catch_unwind("publish_queue_kick", async {
        if let Err(e) = processor::process_once_guarded().await {
            log::error!("Immediate publish queue processing failed: {}", e);
        }
    });
}

pub async fn enqueue(
    event: nostr::event::Event,
    event_type: QueueEventType,
    target_relays: Option<Vec<String>>,
    metadata: HashMap<String, String>,
) -> String {
    let outcome = enqueue_inner(event, event_type, target_relays, metadata).await;
    let queue_id = match outcome {
        EnqueueOutcome::Queued(id) | EnqueueOutcome::Superseded(id) => id,
    };
    kick_processor();
    queue_id
}

/// Sign `builder` with the attached signer and [`enqueue`] it: no relay
/// targets, no metadata. The signed event comes back — the id it will be
/// published under is its own — so the caller can record or show it.
pub async fn enqueue_builder(
    builder: nostr::event::EventBuilder,
    event_type: QueueEventType,
) -> StdResult<nostr::event::Event, String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let expected_pk = crate::stores::auth_store::get_pubkey()
        .and_then(|pk| nostr::key::PublicKey::parse(&pk).ok());
    enqueue_builder_for_session(builder, event_type, expected_pk, session_gen, None).await
}

/// Sign `builder` strictly within `session_gen` (and matching `expected_pubkey`
/// when provided) and [`enqueue`] it to `target_relays` (or default WRITE relays
/// when `None`). Aborts before signing or enqueuing if the session changes.
pub async fn enqueue_builder_for_session(
    builder: nostr::event::EventBuilder,
    event_type: QueueEventType,
    expected_pubkey: Option<nostr::key::PublicKey>,
    session_gen: u64,
    target_relays: Option<Vec<String>>,
) -> StdResult<nostr::event::Event, String> {
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Session changed before signing event".to_string());
    }
    let event =
        signing::sign_event_builder_for_session(builder, expected_pubkey, Some(session_gen))
            .await?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Session changed before enqueueing signed event".to_string());
    }
    if let Some(expected) = expected_pubkey
        && event.pubkey != expected
    {
        return Err("Signed event pubkey mismatch".to_string());
    }
    enqueue(event.clone(), event_type, target_relays, HashMap::new()).await;
    Ok(event)
}

/// Collect `extra_relays ∪ current_user_write_relays` (deduplicated, trimmed,
/// valid `ws://`/`wss://` URLs). Returns `None` when `extra_relays` contributes
/// zero valid URLs so callers fall back cleanly to normal pool WRITE routing.
async fn merge_extra_relays_with_write_outbox(extra_relays: &[String]) -> Option<Vec<String>> {
    let mut seen = std::collections::HashSet::new();
    let mut merged = Vec::new();
    let mut added_extra = false;

    for raw in extra_relays {
        let trimmed = raw.trim().trim_end_matches('/');
        if trimmed.is_empty() || nostr::types::url::RelayUrl::parse(trimmed).is_err() {
            continue;
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            merged.push(trimmed.to_string());
            added_extra = true;
        }
    }

    if !added_extra {
        return None;
    }

    if let Some(client) = crate::stores::nostr_client::get_client() {
        let write_relays = client
            .relays()
            .with_capabilities(nostr_sdk::relay::RelayCapabilities::WRITE)
            .await;
        for url in write_relays.keys() {
            let normalized = url.as_str().trim().trim_end_matches('/');
            if seen.insert(normalized.to_ascii_lowercase()) {
                merged.push(normalized.to_string());
            }
        }
    }

    Some(merged)
}

/// Enqueue a pre-signed public event for delivery to `extra_relays` **and** the
/// user's current NIP-65 WRITE outbox relays, with `ALLOW_WRITE_FALLBACK = "1"`
/// so unreachable room/community relays never silently drop the publish.
pub async fn enqueue_to_relays_and_outbox(
    event: nostr::event::Event,
    event_type: QueueEventType,
    extra_relays: &[String],
) -> String {
    match merge_extra_relays_with_write_outbox(extra_relays).await {
        Some(targets) => {
            let mut metadata = HashMap::new();
            metadata.insert(processor::ALLOW_WRITE_FALLBACK.to_string(), "1".to_string());
            enqueue(event, event_type, Some(targets), metadata).await
        }
        None => enqueue(event, event_type, None, HashMap::new()).await,
    }
}

/// Sign `builder` with the attached signer (session-generation guarded) and
/// enqueue it to `extra_relays ∪ user_write_relays` with `ALLOW_WRITE_FALLBACK`.
///
/// Use for room-scoped or community-scoped public events (NIP-53 Nests
/// 30312/10312/1311/4312/7, NIP-72 Communities 34550..34554/4550..4554/1111/1984)
/// that must reach both the room/community relays and the author's outbox.
pub async fn enqueue_builder_to_relays_and_outbox(
    builder: nostr::event::EventBuilder,
    event_type: QueueEventType,
    extra_relays: &[String],
) -> StdResult<nostr::event::Event, String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let expected_pk = crate::stores::auth_store::get_pubkey()
        .and_then(|pk| nostr::key::PublicKey::parse(&pk).ok());
    let event =
        signing::sign_event_builder_for_session(builder, expected_pk, Some(session_gen)).await?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Session changed before enqueueing signed event".to_string());
    }
    enqueue_to_relays_and_outbox(event.clone(), event_type, extra_relays).await;
    Ok(event)
}

/// Enqueue a best-effort silent event (e.g., optional legacy interop receipt) to
/// `extra_relays ∪ user_write_relays`. Permanent relay rejections abort quietly
/// instead of pinning red failure indicators in the UI.
#[cfg_attr(not(feature = "bch"), allow(dead_code))]
pub async fn enqueue_best_effort_silent_to_relays_and_outbox(
    event: nostr::event::Event,
    event_type: QueueEventType,
    extra_relays: &[String],
) -> String {
    let mut metadata = HashMap::new();
    metadata.insert(processor::BEST_EFFORT_SILENT.to_string(), "1".to_string());
    match merge_extra_relays_with_write_outbox(extra_relays).await {
        Some(targets) => {
            metadata.insert(processor::ALLOW_WRITE_FALLBACK.to_string(), "1".to_string());
            enqueue(event, event_type, Some(targets), metadata).await
        }
        None => enqueue(event, event_type, None, metadata).await,
    }
}

/// Sign `builder` (session-generation guarded) and enqueue as best-effort silent.
#[cfg_attr(not(feature = "bch"), allow(dead_code))]
pub async fn enqueue_builder_best_effort_silent_to_relays_and_outbox(
    builder: nostr::event::EventBuilder,
    event_type: QueueEventType,
    extra_relays: &[String],
) -> StdResult<nostr::event::Event, String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let expected_pk = crate::stores::auth_store::get_pubkey()
        .and_then(|pk| nostr::key::PublicKey::parse(&pk).ok());
    let event =
        signing::sign_event_builder_for_session(builder, expected_pk, Some(session_gen)).await?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Session changed before enqueueing signed event".to_string());
    }
    enqueue_best_effort_silent_to_relays_and_outbox(event.clone(), event_type, extra_relays).await;
    Ok(event)
}

/// [`enqueue_builder`], with the queue entry's id too — for a caller that
/// reports the entry.
pub async fn enqueue_builder_tracked(
    builder: nostr::event::EventBuilder,
    event_type: QueueEventType,
) -> StdResult<(String, nostr::event::Event), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let expected_pk = crate::stores::auth_store::get_pubkey()
        .and_then(|pk| nostr::key::PublicKey::parse(&pk).ok());
    let event =
        signing::sign_event_builder_for_session(builder, expected_pk, Some(session_gen)).await?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Session changed before enqueueing signed event".to_string());
    }
    let queue_id = enqueue(event.clone(), event_type, None, HashMap::new()).await;
    Ok((queue_id, event))
}

/// Metadata key marking a queued event whose delivery is STRICT-TARGET:
/// it is sent to exactly `target_relays` (after connecting any that are not
/// in the pool) and to nothing else. There is no WRITE-relay fallback and no
/// broadcast, so a failure to reach a target is reported, never papered over
/// by disclosing the event elsewhere.
pub const STRICT_TARGET: &str = "strict_target";

/// Enqueue `event` for delivery to exactly `relays` and nothing else.
///
/// For events whose audience must be bounded: a NIP-59 gift wrap names its
/// recipient in its `p` tag, so broadcasting it to every write relay tells
/// every one of them who is talking to whom. Delivery connects relays that
/// are not in the pool yet. An empty `relays` is refused: a strict send with
/// no target has nowhere to go, and silently widening it is exactly what
/// this function exists to prevent.
pub async fn enqueue_targeted(
    event: nostr::event::Event,
    event_type: QueueEventType,
    relays: Vec<String>,
    mut metadata: HashMap<String, String>,
) -> StdResult<String, String> {
    let relays: Vec<String> = relays
        .into_iter()
        .filter(|url| !url.trim().is_empty())
        .collect();
    if relays.is_empty() {
        return Err("No relay to deliver this event to".to_string());
    }
    metadata.insert(STRICT_TARGET.to_string(), "1".to_string());
    let outcome = enqueue_inner(event, event_type, Some(relays), metadata).await;
    let queue_id = match outcome {
        EnqueueOutcome::Queued(id) | EnqueueOutcome::Superseded(id) => id,
    };
    kick_processor();
    Ok(queue_id)
}

/// Sign `builder` with the attached signer (session-generation guarded) and
/// enqueue it strictly to `relays` (`STRICT_TARGET = "1"`), never widening to
/// public broadcast relays. Ideal for `kind 10013` Private Outbox storage.
pub async fn enqueue_builder_targeted(
    builder: nostr::event::EventBuilder,
    event_type: QueueEventType,
    relays: Vec<String>,
) -> StdResult<nostr::event::Event, String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let expected_pk = crate::stores::auth_store::get_pubkey()
        .and_then(|pk| nostr::key::PublicKey::parse(&pk).ok());
    let event =
        signing::sign_event_builder_for_session(builder, expected_pk, Some(session_gen)).await?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Session changed before enqueueing signed event".to_string());
    }
    enqueue_targeted(event.clone(), event_type, relays, HashMap::new()).await?;
    Ok(event)
}

/// Enqueue `event` and return the `EventId` that will be published: the
/// event's own id, or — when a newer version of the same replaceable event
/// is already queued — that version's id.
///
/// For callers that persist a reference to the published event (Cashu token
/// and history linkage). Never synthesize an id, and never report the
/// passed-in event as published when it was superseded.
// Only the Cashu wallet needs the published id today; builds without that
// feature (Play Store) compile the callers out.
#[cfg_attr(not(feature = "cashu"), allow(dead_code))]
pub async fn enqueue_and_return_id(
    event: nostr::event::Event,
    event_type: QueueEventType,
    target_relays: Option<Vec<String>>,
    metadata: HashMap<String, String>,
) -> EventId {
    let own_id = event.id;
    let outcome = enqueue_inner(event, event_type, target_relays, metadata).await;
    let published_id = match outcome {
        EnqueueOutcome::Queued(_) => own_id,
        EnqueueOutcome::Superseded(newer_queue_id) => {
            let binding = PUBLISH_QUEUE.resolve().events();
            let queue_events = binding.read();
            queue_events
                .iter()
                .find(|e| e.id == newer_queue_id)
                .and_then(|e| EventId::parse(&e.event_id).ok())
                .unwrap_or(own_id)
        }
    };
    kick_processor();
    published_id
}

pub async fn retry(id: &str) {
    let updated = {
        let queue = PUBLISH_QUEUE.resolve();
        let mut events = queue.events();
        let mut events_guard = events.write();
        if let Some(event) = events_guard.iter_mut().find(|e| e.id == id) {
            event.retry_count = 0;
            event.status = QueueEventStatus::Pending;
            event.last_retry_at = None;
            Some(event.clone())
        } else {
            None
        }
    };
    if let Some(updated) = updated {
        let _ = persistence::update_queued_event(&updated).await;
        processor::notify_queue_state_changed();
        processor::notify_queue();
    }
}

pub async fn retry_all_failed() {
    let ids: Vec<String> = {
        let queue = PUBLISH_QUEUE.resolve();
        queue
            .events()
            .read()
            .iter()
            .filter(|e| {
                matches!(
                    e.status,
                    QueueEventStatus::Failed { .. }
                        | QueueEventStatus::MaxRetriesExceeded { .. }
                        | QueueEventStatus::PartialFailure
                )
            })
            .map(|e| e.id.clone())
            .collect()
    };
    for id in ids {
        retry(&id).await;
    }
}

pub async fn abort(id: &str) {
    let updated = {
        let queue = PUBLISH_QUEUE.resolve();
        let mut events = queue.events();
        let mut events_guard = events.write();
        if let Some(event) = events_guard.iter_mut().find(|e| e.id == id) {
            event.status = QueueEventStatus::Aborted;
            Some(event.clone())
        } else {
            None
        }
    };
    if let Some(updated) = updated {
        let _ = persistence::update_queued_event(&updated).await;
        processor::notify_queue_state_changed();
        processor::notify_queue();
    }
}

pub async fn clear_completed() {
    let ids: Vec<String> = {
        let queue = PUBLISH_QUEUE.resolve();
        queue
            .events()
            .read()
            .iter()
            .filter(|e| {
                matches!(
                    e.status,
                    QueueEventStatus::Success
                        | QueueEventStatus::PartialFailure
                        | QueueEventStatus::Aborted
                )
            })
            .map(|e| e.id.clone())
            .collect()
    };
    for id in ids {
        processor::deque(&id).await;
    }
}

/// Count of queued events requiring attention or still in flight.
/// Intentionally excludes `Success`, `PartialFailure` (already accepted by at
/// least one relay), and `Aborted` so partial relay rejections never pin an
/// infinite header badge.
pub fn get_pending_count() -> usize {
    let queue = PUBLISH_QUEUE.resolve();
    queue
        .events()
        .read()
        .iter()
        .filter(|e| {
            let silent = e
                .metadata
                .get(processor::BEST_EFFORT_SILENT)
                .map(String::as_str)
                == Some("1");
            if silent {
                return false;
            }
            matches!(
                e.status,
                QueueEventStatus::Pending
                    | QueueEventStatus::Publishing
                    | QueueEventStatus::Failed { .. }
                    | QueueEventStatus::MaxRetriesExceeded { .. }
            )
        })
        .count()
}

/// Events still waiting for a terminal outcome.
pub fn pending_count() -> usize {
    let queue = PUBLISH_QUEUE.resolve();
    queue
        .events()
        .peek()
        .iter()
        .filter(|e| matches!(e.status, QueueEventStatus::Pending | QueueEventStatus::Publishing))
        .count()
}

/// Deliver as many queued events as possible before the session ends,
/// bounded by `deadline`.
///
/// Called before the client is rebuilt without a signer (logout): queued
/// events are already signed, so delivery does not need the signer — but it
/// does need the relay pool with the user's write relays, which the rebuild
/// replaces. The background processor is stopped first so the two do not
/// race; whatever remains queued stays persisted for that account and is
/// surfaced to the user. Returns the number of events still pending.
pub async fn drain_before_shutdown(deadline: std::time::Duration) -> usize {
    use futures::FutureExt;
    processor::stop_processor();
    let started = universal_time::Instant::now();
    let notify = processor::queue_state_notify();
    loop {
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let pending = pending_count();
        if pending == 0 || processor::due_pending_count() == 0 || started.elapsed() >= deadline {
            persistence::flush_pending_writes().await;
            return pending;
        }
        let remaining = deadline.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            persistence::flush_pending_writes().await;
            return pending_count();
        }
        // Runs a drain pass that ignores `session_current` (safe even if
        // `supersede_session()` already ran) and immediately recovers any
        // orphaned `Publishing` rows once `PROCESSING_LOCK` is held.
        // No-ops while an existing background pass holds the guard; that pass
        // signals `QUEUE_STATE_NOTIFY` on drop, waking us immediately.
        if let Err(e) = processor::process_once_drain_guarded(remaining).await {
            log::warn!("Drain pass failed: {e}");
        }
        let elapsed = started.elapsed();
        if elapsed >= deadline || pending_count() == 0 || processor::due_pending_count() == 0 {
            persistence::flush_pending_writes().await;
            return pending_count();
        }
        let step_ms = deadline
            .saturating_sub(elapsed)
            .min(std::time::Duration::from_millis(500))
            .as_millis()
            .max(1)
            .min(u32::MAX as u128) as u32;
        let wait_fut = notified.fuse();
        let timer_fut = crate::platform::timer::sleep_ms(step_ms).fuse();
        futures::pin_mut!(wait_fut, timer_fut);
        futures::select! {
            _ = wait_fut => {}
            _ = timer_fut => {}
        }
    }
}

/// Whether `event` belongs to `account` (a hex pubkey, any case). Checks
/// `owner_pubkey` when present (preserving ephemeral-signed NIP-17 wraps,
/// Marmot MLS events, and Mostro trade-key events) and falls back to the
/// NIP-01 signing `pubkey` for pre-upgrade persisted entries. Signed out
/// (`None`): owned by nobody.
fn owned_by(account: Option<&str>, event: &QueuedEvent) -> bool {
    let owner = event.owner_pubkey.as_deref().unwrap_or(&event.pubkey);
    account.is_some_and(|account| account.eq_ignore_ascii_case(owner))
}

/// Empty the in-memory queue: the session that owned it has ended.
///
/// Called from `set_read_only` once [`drain_before_shutdown`] has returned.
/// What the drain could not deliver is already persisted for its account —
/// every queue mutation is written through — so nothing is lost, and nothing
/// of that account may stay in memory: [`load_from_storage`] merges into
/// whatever is there, and the processor publishes every pending event
/// without asking who signed it.
pub fn forget_in_memory() {
    let queue = PUBLISH_QUEUE.resolve();
    *queue.events().write() = Vec::new();
}

/// Load the persisted queue for the signed-in account, aborting before writing
/// `PUBLISH_QUEUE` if `session_gen` changed while reading storage.
///
/// The persisted store is shared across accounts (one IndexedDB database /
/// one file), and every queued event carries its signer's pubkey: only the
/// current account's events are in memory, so another account's signed,
/// undelivered events are never published from this session. They stay in
/// the store for that account's next login. Signed out, nothing is loaded.
pub async fn load_from_storage_for_session(session_gen: u64) {
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    let account = active_account_pubkey()
        .filter(|_| *crate::stores::nostr_client::HAS_SIGNER.peek());
    let account = account.as_deref();
    match persistence::get_all_queued_events().await {
        Ok(loaded) => {
            if !crate::stores::auth_store::session_current(session_gen) {
                log::debug!("load_from_storage_for_session: session changed while loading, discarding");
                return;
            }
            let queue = PUBLISH_QUEUE.resolve();
            // Only this account's events may be in memory, whichever side they
            // arrive from. Logout empties the queue ([`forget_in_memory`]); a
            // login that did not follow a logout must not carry the previous
            // account's events into this session.
            let mut current: Vec<QueuedEvent> = queue
                .events()
                .read()
                .iter()
                .filter(|event| owned_by(account, event))
                .cloned()
                .collect();

            let mut loaded: Vec<QueuedEvent> = loaded
                .into_iter()
                .filter(|event| owned_by(account, event))
                .collect();
            for event in &mut loaded {
                if matches!(event.status, QueueEventStatus::Publishing) {
                    log::warn!(
                        "Resetting stuck Publishing event {} to Pending",
                        event.event_id
                    );
                    event.status = QueueEventStatus::Pending;
                }
            }

            let existing_ids: HashSet<String> =
                current.iter().map(|e| e.event_id.clone()).collect();
            for event in loaded {
                if !existing_ids.contains(&event.event_id) {
                    current.push(event);
                }
            }

            *queue.events().write() = current;
            log::info!(
                "Loaded events from storage (merged, total: {})",
                queue.events().read().len()
            );
        }
        Err(e) => {
            log::warn!("Failed to load publish queue from storage: {}", e);
        }
    }
}

pub fn get_status(queue_id: &str) -> Option<QueueEventStatus> {
    let queue = PUBLISH_QUEUE.resolve();
    queue
        .events()
        .read()
        .iter()
        .find(|e| e.id == queue_id)
        .map(|e| e.status.clone())
}

/// The queued entry that supersedes `event`: same pubkey + kind (+ `d` tag
/// for addressable kinds) and not older. Used by [`enqueue_and_await`] when
/// the entry it is waiting on is coalesced away.
fn superseding_entry(event: &nostr::event::Event) -> Option<(String, String)> {
    let is_addressable = event.kind.is_addressable();
    let d_tag = event.tags.identifier().map(|s| s.to_string());
    let binding = PUBLISH_QUEUE.resolve().events();
    let queue_events = binding.read();
    queue_events
        .iter()
        .filter(|e| {
            e.event_id != event.id.to_hex()
                && e.pubkey == event.pubkey.to_hex()
                && e.kind == Some(event.kind)
                && (!is_addressable || e.d_tag == d_tag)
                && e.created_at >= event.created_at.as_secs()
        })
        .max_by_key(|e| e.created_at)
        .map(|e| (e.id.clone(), e.event_id.clone()))
}

/// Enqueue `event` and wait until the queue reports a terminal outcome.
///
/// Returns the hex id of the event that was published. When a newer version
/// of the same replaceable event is queued while waiting, the wait follows
/// that version (the older one is never published) instead of timing out on
/// an entry that no longer exists. Delivery to at least one relay counts as
/// published, matching the queue's own classification.
pub async fn enqueue_and_await(
    event: nostr::event::Event,
    event_type: QueueEventType,
    target_relays: Option<Vec<String>>,
    metadata: HashMap<String, String>,
) -> StdResult<String, String> {
    let mut published_event_id = event.id.to_hex();
    let outcome = enqueue_inner(event.clone(), event_type, target_relays, metadata).await;
    let mut queue_id = match outcome {
        EnqueueOutcome::Queued(id) => {
            kick_processor();
            id
        }
        EnqueueOutcome::Superseded(newer_queue_id) => {
            if let Some(newer_eid) = {
                let binding = PUBLISH_QUEUE.resolve().events();
                let queue_events = binding.read();
                queue_events
                    .iter()
                    .find(|e| e.id == newer_queue_id)
                    .map(|e| e.event_id.clone())
            } {
                published_event_id = newer_eid;
            }
            kick_processor();
            newer_queue_id
        }
    };

    if let Err(e) = processor::process_once_guarded().await {
        return Err(format!("Publish queue processing failed: {}", e));
    }

    use futures::FutureExt;
    let deadline = std::time::Duration::from_secs(20);
    let started = universal_time::Instant::now();
    let notify = processor::queue_state_notify();
    loop {
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let status = get_status(&queue_id);
        match status {
            Some(QueueEventStatus::Success | QueueEventStatus::PartialFailure) => {
                return Ok(published_event_id)
            }
            Some(QueueEventStatus::Failed { error }) => return Err(error),
            Some(QueueEventStatus::MaxRetriesExceeded { error }) => return Err(error),
            Some(QueueEventStatus::Aborted) => return Err("Publish aborted".to_string()),
            Some(QueueEventStatus::Pending | QueueEventStatus::Publishing) => {}
            None => match superseding_entry(&event) {
                Some((newer_queue_id, newer_event_id)) => {
                    log::info!(
                        "Enqueued event {} was superseded by {}; awaiting the newer version",
                        published_event_id,
                        newer_event_id
                    );
                    queue_id = newer_queue_id;
                    published_event_id = newer_event_id;
                    continue;
                }
                None => {
                    return Err("Event left the publish queue before delivery".to_string());
                }
            },
        }
        let elapsed = started.elapsed();
        if elapsed >= deadline {
            return Err("Timed out waiting for event to be published to relays".to_string());
        }
        let remaining_ms = deadline
            .saturating_sub(elapsed)
            .min(std::time::Duration::from_secs(1))
            .as_millis()
            .max(1)
            .min(u32::MAX as u128) as u32;
        let wait_fut = notified.fuse();
        let timer_fut = crate::platform::timer::sleep_ms(remaining_ms).fuse();
        futures::pin_mut!(wait_fut, timer_fut);
        futures::select! {
            _ = wait_fut => {}
            _ = timer_fut => {}
        }
    }
}

pub fn start_processor() {
    processor::start_publish_queue_processor();
    processor::resume_gossip_propagation();
}

type StdResult<T, E> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    fn queued(pubkey: &str) -> QueuedEvent {
        QueuedEvent {
            id: format!("queue-{pubkey}"),
            event_json: "{}".to_string(),
            event_type: QueueEventType::Note,
            event_id: "event".to_string(),
            pubkey: pubkey.to_string(),
            status: QueueEventStatus::Pending,
            target_relays: None,
            created_at: 1,
            retry_count: 0,
            max_retries: 5,
            last_retry_at: None,
            metadata: HashMap::new(),
            kind: None,
            d_tag: None,
            owner_pubkey: None,
            relay_outcomes: HashMap::new(),
        }
    }

    #[test]
    fn owned_by_preserves_ephemeral_signed_events_for_account() {
        let mut ephemeral = queued("ephemeral_key_hex");
        ephemeral.owner_pubkey = Some("account_a_hex".to_string());
        assert!(owned_by(Some("account_a_hex"), &ephemeral));
        assert!(owned_by(Some("ACCOUNT_A_HEX"), &ephemeral));
        assert!(!owned_by(Some("account_b_hex"), &ephemeral));
        assert!(!owned_by(None, &ephemeral));

        // Legacy persisted entries without `owner_pubkey` fall back to `pubkey`.
        let legacy = queued("account_a_hex");
        assert!(owned_by(Some("account_a_hex"), &legacy));
        assert!(!owned_by(Some("account_b_hex"), &legacy));
    }

    /// The in-memory queue is one account's. It used to survive logout, and
    /// the next login merged its own events into it.
    #[test]
    fn forget_in_memory_empties_the_queue() {
        // The queue is a global signal, which belongs to a runtime.
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus::core::ScopeId::ROOT, || {
            *PUBLISH_QUEUE.resolve().events().write() = vec![queued("aa"), queued("bb")];
            assert_eq!(pending_count(), 2);

            forget_in_memory();

            assert!(PUBLISH_QUEUE.resolve().events().read().is_empty());
        });
    }

    #[test]
    fn owned_by_matches_the_account_in_any_case_and_nobody_when_signed_out() {
        let event = queued(&"AA".repeat(32));
        assert!(owned_by(Some(&"aa".repeat(32)), &event));
        assert!(owned_by(Some(&"AA".repeat(32)), &event));
        assert!(!owned_by(Some(&"bb".repeat(32)), &event));
        assert!(!owned_by(None, &event));
    }
}
