use super::super::*;
use super::fetch::fetch_zap_receipt_counts;
use crate::stores::nostr_client::get_client;
use crate::stores::relay::refusal::{self, CommandLane};
use futures::{join, FutureExt, StreamExt};
use nostr::message::{ClientMessage, RelayMessage, SubscriptionId};
use nostr::prelude::{EventId, Filter, Kind};
use nostr_sdk::relay::{Relay, RelayNotification, RelayStatus};
use std::num::NonZeroUsize;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use universal_time::Instant;

#[derive(Clone, Eq, Hash, PartialEq)]
struct Nip45CacheKey {
    relay_url: String,
    kind: u16,
}

/// NIP-45 support status for a relay
#[derive(Clone)]
struct Nip45SupportStatus {
    /// Whether relay supports COUNT
    supported: bool,
    /// When this status was recorded
    checked_at: Instant,
}

impl Nip45SupportStatus {
    fn new(supported: bool) -> Self {
        Self {
            supported,
            checked_at: Instant::now(),
        }
    }

    /// Negative results expire after 10 minutes (relay may have been updated)
    /// Positive results don't expire (once confirmed, unlikely to change)
    fn is_valid(&self) -> bool {
        if self.supported {
            true
        } else {
            self.checked_at.elapsed() < Duration::from_secs(600)
        }
    }
}

/// Maximum `(relay_url, kind)` entries tracked in the NIP-45 support cache.
const MAX_NIP45_SUPPORT_ENTRIES: usize = 512;

/// Cache for tracking which relays support NIP-45 COUNT
///
/// - `Nip45SupportStatus { supported: true }`: Relay supports COUNT (permanent)
/// - `Nip45SupportStatus { supported: false }`: Relay failed COUNT (TTL: 10 minutes)
/// - Not present: Unknown, needs testing
static NIP45_SUPPORT: OnceLock<Mutex<lru::LruCache<Nip45CacheKey, Nip45SupportStatus>>> =
    OnceLock::new();

/// Get or initialize the bounded NIP-45 support cache
fn get_nip45_cache() -> &'static Mutex<lru::LruCache<Nip45CacheKey, Nip45SupportStatus>> {
    NIP45_SUPPORT.get_or_init(|| {
        Mutex::new(lru::LruCache::new(
            NonZeroUsize::new(MAX_NIP45_SUPPORT_ENTRIES)
                .expect("MAX_NIP45_SUPPORT_ENTRIES > 0"),
        ))
    })
}

/// Maximum time to wait for an in-flight NIP-42 AUTH handshake after a relay
/// answers a NIP-45 `COUNT` with `CLOSED: auth-required:`.
const COUNT_AUTH_RETRY_WAIT: Duration = Duration::from_millis(1_500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CountAttemptState {
    AwaitingCount { retried_after_auth: bool },
    AwaitingAuth,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CountFrameStep {
    Continue,
    Done(usize),
    WaitForAuth,
    RetryCount,
    Fail(String),
}

/// Pure state transition for one `RelayNotification` during a NIP-45 `COUNT`
/// request (HLL intentionally deferred; returns exact `count` or transitions
/// once through NIP-42 AUTH retry on `CLOSED: auth-required:`).
fn step_count_notification(
    state: &mut CountAttemptState,
    sub_id: &SubscriptionId,
    auth_available: bool,
    notif: &RelayNotification,
) -> CountFrameStep {
    match *state {
        CountAttemptState::AwaitingCount { retried_after_auth } => match notif {
            RelayNotification::Message { message } => match message.as_ref() {
                RelayMessage::Count {
                    subscription_id,
                    count,
                } if subscription_id.as_ref() == sub_id => CountFrameStep::Done(*count),
                RelayMessage::Closed {
                    subscription_id,
                    message,
                } if subscription_id.as_ref() == sub_id => {
                    if !retried_after_auth
                        && auth_available
                        && refusal::is_auth_required_refusal(message)
                    {
                        *state = CountAttemptState::AwaitingAuth;
                        CountFrameStep::WaitForAuth
                    } else {
                        CountFrameStep::Fail(message.to_string())
                    }
                }
                _ => CountFrameStep::Continue,
            },
            RelayNotification::RelayStatus {
                status:
                    RelayStatus::Disconnected
                    | RelayStatus::Terminated
                    | RelayStatus::Banned
                    | RelayStatus::Shutdown,
            } => CountFrameStep::Fail("relay disconnected".to_string()),
            _ => CountFrameStep::Continue,
        },
        CountAttemptState::AwaitingAuth => match notif {
            RelayNotification::Authenticated => {
                *state = CountAttemptState::AwaitingCount {
                    retried_after_auth: true,
                };
                CountFrameStep::RetryCount
            }
            RelayNotification::AuthenticationFailed => {
                CountFrameStep::Fail("NIP-42 authentication failed".to_string())
            }
            RelayNotification::RelayStatus {
                status:
                    RelayStatus::Disconnected
                    | RelayStatus::Terminated
                    | RelayStatus::Banned
                    | RelayStatus::Shutdown,
            } => CountFrameStep::Fail("relay disconnected during NIP-42 auth".to_string()),
            _ => CountFrameStep::Continue,
        },
    }
}

/// Issue a single NIP-45 `COUNT` over `relay.notifications()` with explicit
/// one-shot NIP-42 AUTH retry (if the relay replies `CLOSED: auth-required:`,
/// waits briefly for `RelayNotification::Authenticated` and retries once).
async fn count_events_with_auth_retry(
    relay: &Relay,
    filter: Filter,
    timeout: Duration,
) -> Result<usize, (String, bool)> {
    let mut notifications = relay.notifications();
    let mut sub_id = SubscriptionId::generate();
    relay
        .send_msg(ClientMessage::count(sub_id.clone(), filter.clone()))
        .await
        .map_err(|e| (e.to_string(), false))?;

    let auth_available = refusal::is_auth_available();
    let mut state = CountAttemptState::AwaitingCount {
        retried_after_auth: false,
    };
    let overall_start = Instant::now();
    let mut phase_deadline = Box::pin(crate::platform::timer::sleep(timeout).fuse());

    loop {
        let next_notif = notifications.next().fuse();
        futures::pin_mut!(next_notif);
        let notif = futures::select! {
            item = next_notif => item,
            _ = phase_deadline => {
                let reason = match state {
                    CountAttemptState::AwaitingAuth => "NIP-42 auth timeout during COUNT".to_string(),
                    CountAttemptState::AwaitingCount { .. } => "COUNT timeout".to_string(),
                };
                return Err((reason, false));
            }
        };
        let Some(notif) = notif else {
            return Err(("relay notification stream ended".to_string(), false));
        };
        match step_count_notification(&mut state, &sub_id, auth_available, &notif) {
            CountFrameStep::Continue => {}
            CountFrameStep::Done(count) => return Ok(count),
            CountFrameStep::WaitForAuth => {
                let remaining = timeout.saturating_sub(overall_start.elapsed());
                let wait = remaining.min(COUNT_AUTH_RETRY_WAIT).max(Duration::from_millis(200));
                phase_deadline = Box::pin(crate::platform::timer::sleep(wait).fuse());
            }
            CountFrameStep::RetryCount => {
                sub_id = SubscriptionId::generate();
                relay
                    .send_msg(ClientMessage::count(sub_id.clone(), filter.clone()))
                    .await
                    .map_err(|e| (e.to_string(), false))?;
                let remaining = timeout
                    .saturating_sub(overall_start.elapsed())
                    .max(Duration::from_millis(500));
                phase_deadline = Box::pin(crate::platform::timer::sleep(remaining).fuse());
            }
            CountFrameStep::Fail(reason) => {
                let fb = refusal::record_relay_feedback(relay.url(), CommandLane::Count, &reason);
                return Err((reason, fb.rate_limited));
            }
        }
    }
}

/// Attempt to get COUNT from relays that support NIP-45
///
/// This is a best-effort optimization - if no relays support COUNT or
/// all COUNT requests fail, returns None and caller should fall back
/// to full event fetch.
///
/// # Arguments
/// * `event_id` - The event to count interactions for
/// * `kind` - The interaction kind to count (Reaction, Repost, etc.)
/// * `timeout` - Short timeout for COUNT request (should be quick)
///
/// # Returns
/// * `Some(count)` - COUNT succeeded on at least one relay
/// * `None` - COUNT not supported or failed on all relays
async fn try_count_from_relays(event_id: &EventId, kind: Kind, timeout: Duration) -> Option<usize> {
    use futures::future::join_all;
    use nostr_sdk::relay::RelayCapabilities;

    let client = get_client()?;
    let filter = Filter::new().kind(kind).event(*event_id);
    let relays = client
        .relays()
        .with_capabilities(RelayCapabilities::READ)
        .await;
    let count_timeout = Duration::from_millis(timeout.as_millis().min(2000) as u64);

    let mut candidates = Vec::new();
    for (url, relay) in relays.into_iter() {
        if relay.status() != RelayStatus::Connected {
            continue;
        }
        if refusal::is_lane_rate_limited(&url, CommandLane::Count) {
            continue;
        }
        let url_str = url.to_string();
        // Skip relays whose NIP-11 document explicitly omits NIP-45.
        if crate::stores::relay::nip11_info::advertises_nip(&url_str, 45) == Some(false) {
            continue;
        }
        let cache_key = Nip45CacheKey {
            relay_url: url_str,
            kind: kind.as_u16(),
        };
        let should_try = {
            let mut cache = get_nip45_cache().lock().unwrap_or_else(|poisoned| {
                log::warn!("NIP-45 cache mutex was poisoned, recovering");
                poisoned.into_inner()
            });
            match cache.get(&cache_key) {
                Some(status) if status.is_valid() => status.supported,
                Some(_) => {
                    cache.pop(&cache_key);
                    true
                }
                None => true,
            }
        };
        if should_try {
            candidates.push((url, relay, cache_key));
            if candidates.len() >= 5 {
                break;
            }
        }
    }

    if candidates.is_empty() {
        return None;
    }

    // Fan out COUNT concurrently across candidate relays and take the maximum
    // reported total rather than returning the first (possibly partial) relay.
    let results = join_all(candidates.into_iter().map(|(url, relay, cache_key)| {
        let filter = filter.clone();
        async move {
            let res = count_events_with_auth_retry(&relay, filter, count_timeout).await;
            (url, cache_key, res)
        }
    }))
    .await;

    let mut max_count: Option<usize> = None;
    let mut cache = get_nip45_cache().lock().unwrap_or_else(|poisoned| {
        log::warn!("NIP-45 cache mutex was poisoned, recovering");
        poisoned.into_inner()
    });
    for (url, cache_key, res) in results {
        match res {
            Ok(count) => {
                cache.put(cache_key, Nip45SupportStatus::new(true));
                log::debug!("COUNT from {}: {} events", url, count);
                max_count = Some(max_count.map_or(count, |cur| cur.max(count)));
            }
            Err((e, is_rate_limited)) => {
                if !is_rate_limited {
                    cache.put(cache_key, Nip45SupportStatus::new(false));
                }
                log::debug!("COUNT failed on {}: {}", url, e);
            }
        }
    }
    max_count
}

/// Pure NIP-45 count reconciliation helper.
///
/// Never copies unverified NIP-45 `Kind::ZapReceipt` counts directly into
/// `counts.zaps` — zap counts MUST come strictly from verified NIP-57 receipts
/// (`batch_result` or `zap_receipt_result`), failing closed to `0` when
/// verification cannot run or errors (`P3-08`).
struct CountReconciliationPlan {
    counts: InteractionCounts,
    needs_fallback: bool,
    missing_zaps: bool,
    has_reported_zaps: bool,
}

fn prepare_nip45_count_plan(
    reactions: Option<usize>,
    reposts: Option<usize>,
    replies: Option<usize>,
    reported_zaps: Option<usize>,
) -> CountReconciliationPlan {
    let mut counts = InteractionCounts::default();
    let missing_reactions = match reactions {
        Some(count) => {
            counts.likes = count;
            false
        }
        None => true,
    };
    let missing_reposts = match reposts {
        Some(count) => {
            counts.reposts = count;
            false
        }
        None => true,
    };
    let missing_replies = match replies {
        Some(count) => {
            counts.replies = count;
            false
        }
        None => true,
    };
    let missing_zaps = reported_zaps.is_none();
    let has_reported_zaps = reported_zaps.is_some_and(|c| c > 0);
    // Deliberately keep `counts.zaps == 0` until verified NIP-57 receipts are applied.
    CountReconciliationPlan {
        counts,
        needs_fallback: missing_reactions || missing_reposts || missing_replies,
        missing_zaps,
        has_reported_zaps,
    }
}

fn finalize_nip45_counts(
    mut plan: CountReconciliationPlan,
    batch_fallback: Option<InteractionCounts>,
    zap_receipts_result: Option<Result<InteractionCounts, String>>,
) -> InteractionCounts {
    let mut zap_receipts_materialized = false;
    if let Some(fetched) = batch_fallback {
        plan.counts = fetched;
        zap_receipts_materialized = true;
    }
    let needs_zap_details =
        !zap_receipts_materialized && (plan.missing_zaps || plan.has_reported_zaps);
    if needs_zap_details
        && let Some(Ok(fetched)) = zap_receipts_result
    {
        plan.counts.zaps = fetched.zaps;
        plan.counts.zap_amount_sats = fetched.zap_amount_sats;
        plan.counts.bolt12_zap_sats = fetched.bolt12_zap_sats;
        plan.counts.onchain_zap_sats = fetched.onchain_zap_sats;
        plan.counts.user_zapped = fetched.user_zapped;
    }
    plan.counts
}

/// Get interaction counts using COUNT when available, with fallback to full fetch
///
/// This is the COUNT-first strategy with silent fallback:
/// 1. Try COUNT on supporting relays (fast, low bandwidth)
/// 2. If COUNT unavailable, fall back to full event fetch
///
/// Note: COUNT only returns totals, not user's own reaction state.
/// Zap counts are NEVER populated from unverified NIP-45 `COUNT` responses —
/// they are strictly derived from NIP-57 verified zap receipts (failing closed
/// to `0` on verification fetch errors).
pub async fn get_counts_with_count_fallback(
    event_id: &EventId,
    timeout: Duration,
) -> InteractionCounts {
    let (reactions, reposts, replies, reported_zaps) = join!(
        try_count_from_relays(event_id, Kind::Reaction, timeout),
        async {
            let (kind6, kind16) = join!(
                try_count_from_relays(event_id, Kind::Repost, timeout),
                try_count_from_relays(event_id, Kind::GenericRepost, timeout)
            );
            match (kind6, kind16) {
                (Some(a), Some(b)) => Some(a + b),
                _ => None,
            }
        },
        async {
            let (text_notes, comments) = join!(
                try_count_from_relays(event_id, Kind::TextNote, timeout),
                try_count_from_relays(event_id, Kind::Comment, timeout)
            );
            match (text_notes, comments) {
                (Some(text_notes), Some(comments)) => Some(text_notes + comments),
                _ => None,
            }
        },
        try_count_from_relays(event_id, Kind::ZapReceipt, timeout),
    );
    let plan = prepare_nip45_count_plan(reactions, reposts, replies, reported_zaps);

    let batch_fallback = if plan.needs_fallback {
        log::debug!(
            "COUNT incomplete for {}, using full fetch",
            event_id.to_hex()
        );
        match fetch_interaction_counts_batch(vec![*event_id], timeout).await {
            Ok(batch_counts) => batch_counts.get(&event_id.to_hex()).cloned(),
            Err(_) => None,
        }
    } else {
        None
    };

    let zap_receipts_result = if batch_fallback.is_none()
        && (plan.missing_zaps || plan.has_reported_zaps)
    {
        log::debug!("Fetching zap receipt details for {}", event_id.to_hex());
        Some(fetch_zap_receipt_counts(event_id, timeout).await)
    } else {
        None
    };

    finalize_nip45_counts(plan, batch_fallback, zap_receipts_result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nip45_support_cache_enforces_lru_bound() {
        let mut cache = lru::LruCache::new(NonZeroUsize::new(2).unwrap());
        let k1 = Nip45CacheKey {
            relay_url: "wss://r1.example".to_string(),
            kind: 7,
        };
        let k2 = Nip45CacheKey {
            relay_url: "wss://r2.example".to_string(),
            kind: 7,
        };
        let k3 = Nip45CacheKey {
            relay_url: "wss://r3.example".to_string(),
            kind: 7,
        };
        cache.put(k1.clone(), Nip45SupportStatus::new(true));
        cache.put(k2.clone(), Nip45SupportStatus::new(false));
        assert!(cache.get(&k1).is_some_and(|s| s.supported && s.is_valid()));
        cache.put(k3.clone(), Nip45SupportStatus::new(true));
        assert_eq!(cache.len(), 2);
        assert!(cache.get(&k1).is_some());
        assert!(cache.get(&k2).is_none());
        assert!(cache.get(&k3).is_some());
    }

    #[test]
    fn unverified_nip45_zap_count_fails_closed_when_receipt_verification_fails() {
        let plan = prepare_nip45_count_plan(Some(10), Some(2), Some(5), Some(7));
        assert!(!plan.needs_fallback);
        assert!(plan.has_reported_zaps);
        assert_eq!(plan.counts.zaps, 0);

        let failed = finalize_nip45_counts(plan, None, Some(Err("relay timeout".to_string())));
        assert_eq!(failed.likes, 10);
        assert_eq!(failed.reposts, 2);
        assert_eq!(failed.replies, 5);
        assert_eq!(
            failed.zaps, 0,
            "unverified NIP-45 zap count must fail closed to 0 when fetch_zap_receipt_counts fails"
        );
        assert_eq!(failed.zap_amount_sats, 0);
        assert_eq!(failed.user_zapped, None);

        // Verified zap receipts populate zaps, amount, and user_zapped accurately.
        let plan_ok = prepare_nip45_count_plan(Some(10), Some(2), Some(5), Some(7));
        let verified = finalize_nip45_counts(
            plan_ok,
            None,
            Some(Ok(InteractionCounts {
                zaps: 3,
                zap_amount_sats: 1_500,
                user_zapped: Some(true),
                ..Default::default()
            })),
        );
        assert_eq!(verified.zaps, 3);
        assert_eq!(verified.zap_amount_sats, 1_500);
        assert_eq!(verified.user_zapped, Some(true));

        // Zero reported zaps needs no receipt fetch and stays 0.
        let plan_zero = prepare_nip45_count_plan(Some(1), Some(0), Some(0), Some(0));
        assert!(!plan_zero.has_reported_zaps);
        assert!(!plan_zero.missing_zaps);
        let zero = finalize_nip45_counts(plan_zero, None, None);
        assert_eq!(zero.zaps, 0);
    }

    #[test]
    fn count_frame_matching_ignores_other_subs_and_matches_target() {
        let target = SubscriptionId::new("count-sub-1");
        let other = SubscriptionId::new("count-sub-other");
        let mut state = CountAttemptState::AwaitingCount {
            retried_after_auth: false,
        };

        // Unrelated COUNT frame is ignored.
        let other_msg = RelayNotification::Message {
            message: Box::new(RelayMessage::count(other.clone(), 99)),
        };
        assert_eq!(
            step_count_notification(&mut state, &target, true, &other_msg),
            CountFrameStep::Continue
        );

        // Unrelated CLOSED frame is ignored.
        let other_closed = RelayNotification::Message {
            message: Box::new(RelayMessage::closed(other, "unsupported: nope")),
        };
        assert_eq!(
            step_count_notification(&mut state, &target, true, &other_closed),
            CountFrameStep::Continue
        );

        // Matching COUNT frame finishes cleanly.
        let target_msg = RelayNotification::Message {
            message: Box::new(RelayMessage::count(target.clone(), 42)),
        };
        assert_eq!(
            step_count_notification(&mut state, &target, true, &target_msg),
            CountFrameStep::Done(42)
        );
    }

    #[test]
    fn count_auth_required_retries_once_after_authenticated_and_stops_on_second_refusal() {
        let sub1 = SubscriptionId::new("count-auth-1");
        let sub2 = SubscriptionId::new("count-auth-2");
        let mut state = CountAttemptState::AwaitingCount {
            retried_after_auth: false,
        };

        let auth_closed = RelayNotification::Message {
            message: Box::new(RelayMessage::closed(
                sub1.clone(),
                "auth-required: authenticate for COUNT",
            )),
        };
        // With auth available, first auth-required CLOSED enters AwaitingAuth.
        assert_eq!(
            step_count_notification(&mut state, &sub1, true, &auth_closed),
            CountFrameStep::WaitForAuth
        );
        assert_eq!(state, CountAttemptState::AwaitingAuth);

        // Authenticated notification triggers the single retry.
        assert_eq!(
            step_count_notification(&mut state, &sub1, true, &RelayNotification::Authenticated),
            CountFrameStep::RetryCount
        );
        assert_eq!(
            state,
            CountAttemptState::AwaitingCount {
                retried_after_auth: true
            }
        );

        // A second auth-required CLOSED on the retried sub must fail (no infinite loop).
        let second_closed = RelayNotification::Message {
            message: Box::new(RelayMessage::closed(
                sub2.clone(),
                "auth-required: still denied",
            )),
        };
        assert_eq!(
            step_count_notification(&mut state, &sub2, true, &second_closed),
            CountFrameStep::Fail("auth-required: still denied".to_string())
        );

        // Without an attached signer, auth-required fails immediately.
        let mut signed_out = CountAttemptState::AwaitingCount {
            retried_after_auth: false,
        };
        assert_eq!(
            step_count_notification(&mut signed_out, &sub1, false, &auth_closed),
            CountFrameStep::Fail("auth-required: authenticate for COUNT".to_string())
        );

        // Auth failure during AwaitingAuth fails immediately.
        let mut awaiting = CountAttemptState::AwaitingAuth;
        assert_eq!(
            step_count_notification(
                &mut awaiting,
                &sub1,
                true,
                &RelayNotification::AuthenticationFailed,
            ),
            CountFrameStep::Fail("NIP-42 authentication failed".to_string())
        );
    }
}

