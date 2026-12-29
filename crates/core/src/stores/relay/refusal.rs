//! Relay refusal skip-list (plan F1 / R9).
//!
//! Some relays (observed: ditto.pub) answer every backfill REQ with
//! `["CLOSED", <id>, "error: too many subscriptions"]` instead of serving
//! it. The SDK surfaces that as `ClientNotification::Message` carrying a
//! `RelayMessage::Closed`, which the notification dispatcher already
//! consumes — so the dispatcher stamps refused relays here, and fetch
//! paths skip recently-refused relays instead of re-issuing REQs that are
//! guaranteed to be refused (wasted round-trips + error spam on every
//! concurrent backfill).
//!
//! This is a TTL cache, not a blocklist: entries expire after
//! [`REFUSAL_TTL_MS`] and the relay is retried normally. Normal CLOSE
//! acknowledgements ("going offline", empty messages, duplicate-sub
//! notices) do not match the refusal classification and never stamp.
//!
//! # NIP-42 (R9)
//!
//! An `auth-required:` CLOSED is structural, but NOT when it answers a REQ
//! that raced the relay's `AUTH` challenge: the SDK is mid-authentication
//! and re-sends the REQ once it succeeds, so stamping the relay would bench
//! it for the whole TTL for a transient race. The dispatcher therefore marks
//! the relay in [`mark_auth_in_flight`] when it relays the `AUTH` challenge
//! and clears it on the auth `OK`; while a signer is attached
//! ([`set_auth_available`]) and the mark is live, `auth-required` stamps are
//! suppressed ([`should_stamp_auth_required`]). Everything in this module is
//! runtime-free: it is called from the dispatcher's raw thread.
//!
//! The registry is per session: call [`reset_for_session`] on login/logout.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, RwLock};

use nostr::event::EventId;
use nostr::types::url::RelayUrl;

/// How long a refusal stamp keeps a relay out of fetch targets.
pub const REFUSAL_TTL_MS: u64 = 3 * 60 * 1000;

/// How long an authentication-in-flight mark suppresses `auth-required`
/// stamps when no completion is ever observed (the SDK's auth handshake
/// waits 10s for the `OK`; an external signer may take longer). Bounds the
/// damage of a missed [`clear_auth_in_flight`] to a relay re-challenging.
pub const AUTH_IN_FLIGHT_TTL_MS: u64 = 30_000;

/// Classify a `CLOSED` message as a fetch refusal (vs a normal close ack).
///
/// Refusal shapes seen in the wild:
/// - `error: too many subscriptions` (ditto.pub)
/// - `auth-required: ...` (paywall/auth-gated relays)
/// - `blocked: ...` (pubkey/IP blocks)
///
/// Case-insensitive; deliberately narrow so routine close reasons
/// ("going offline", "", "duplicate subscription") never match.
pub fn is_refusal_message(message: &str) -> bool {
    let m = message.trim().to_lowercase();
    if m.is_empty() {
        return false;
    }
    m.starts_with("error:")
        || m.starts_with("auth-required")
        || m.starts_with("blocked:")
        || m.starts_with("restricted:")
        || m.contains("too many subscriptions")
}

/// Structural refusals (R2 review): the relay genuinely will not serve
/// us (paywall/auth gate, pubkey/IP block, restricted access) — a single
/// CLOSED is proof, so these stamp the skip-list immediately. Everything else
/// (generic `error:*`, "too many subscriptions") is TRANSIENT and frequently
/// reflects client-side concurrency (this app itself runs realtime
/// subs + per-relay pagination pages + count backfills against the
/// same relays simultaneously) — those require
/// [`TRANSIENT_REFUSAL_STRIKES`] hits within the TTL before the relay
/// is skipped for user-facing fetches (the common
/// threshold-of-2 refusal rule).
pub fn is_structural_refusal(message: &str) -> bool {
    let m = message.trim().to_lowercase();
    m.starts_with("auth-required")
        || m.starts_with("blocked:")
        || m.starts_with("restricted:")
}

/// R9: is this the NIP-42 gate specifically (`auth-required: ...`)? The one
/// structural refusal an in-flight authentication can still resolve — a
/// `blocked:` refusal is final and always stamps.
pub fn is_auth_required_refusal(message: &str) -> bool {
    message.trim().to_lowercase().starts_with("auth-required")
}

/// Pure decision (R9): should an `auth-required` CLOSED stamp the skip-list?
///
/// Not while a signer is attached AND an authentication for that relay is in
/// flight: the relay refused a REQ that raced its `AUTH` challenge, and the
/// SDK re-sends the REQ once authenticated — stamping would bench the relay
/// for the whole TTL over a transient race. Signed out (no authenticator:
/// nothing will change) or with no auth in flight (the relay refuses a
/// client that is not mid-handshake), the refusal is real.
pub fn should_stamp_auth_required(auth_available: bool, auth_in_flight: bool) -> bool {
    !(auth_available && auth_in_flight)
}

/// Runtime-free mirror of `nostr_client::HAS_SIGNER`. Every GlobalSignal
/// access needs the Dioxus runtime, and `mark_refused` runs on the
/// dispatcher's raw thread; this mirror is written by [`set_auth_available`]
/// from the login/logout choke points instead.
static AUTH_CAPABLE: AtomicBool = AtomicBool::new(false);

/// Mirror the signer state for the refusal registry (R9). `true` once a
/// signer is attached (the client was rebuilt with a NIP-42 authenticator),
/// `false` on logout / read-only mode.
///
/// Call sites: `nostr_client::set_signer` → `reset_for_session(true)`,
/// `nostr_client::set_read_only` → `reset_for_session(false)` (or this
/// directly). Until those land this is test-only, hence the allow.
pub fn set_auth_available(available: bool) {
    AUTH_CAPABLE.store(available, Ordering::SeqCst);
}

/// Runtime-free read of whether a signer (NIP-42 authenticator) is attached.
pub fn is_auth_available() -> bool {
    AUTH_CAPABLE.load(Ordering::SeqCst)
}

fn auth_available() -> bool {
    is_auth_available()
}

#[derive(Clone, Debug)]
struct InFlightAuth {
    expires_at_ms: u64,
    /// Bounded (last 4) NIP-42 AUTH event IDs signed for this relay so unrelated
    /// event `OK` replies never prematurely clear the in-flight auth guard.
    auth_event_ids: Vec<EventId>,
}

/// Relays with a NIP-42 authentication in flight: relay → deadline + signed AUTH event IDs.
static IN_FLIGHT_AUTH: LazyLock<Mutex<HashMap<RelayUrl, InFlightAuth>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn in_flight_map() -> std::sync::MutexGuard<'static, HashMap<RelayUrl, InFlightAuth>> {
    IN_FLIGHT_AUTH.lock().unwrap_or_else(|e| e.into_inner())
}

/// R9: the relay sent an `AUTH` challenge and the SDK is answering it.
/// Called by the notification dispatcher on `RelayMessage::Auth`.
pub fn mark_auth_in_flight(relay_url: &RelayUrl) {
    mark_auth_in_flight_at(relay_url, clock_now_ms());
}

/// Record a newly signed NIP-42 AUTH event ID for `relay_url` before the SDK
/// transmits it on the wire, so `RelayMessage::Ok` only clears `IN_FLIGHT_AUTH`
/// when `event_id` matches an actual AUTH event.
pub fn record_auth_event_id(relay_url: &RelayUrl, event_id: EventId) {
    let now_ms = clock_now_ms();
    let mut map = in_flight_map();
    let entry = map
        .entry(relay_url.clone())
        .or_insert_with(|| InFlightAuth {
            expires_at_ms: now_ms.saturating_add(AUTH_IN_FLIGHT_TTL_MS),
            auth_event_ids: Vec::with_capacity(4),
        });
    entry.expires_at_ms = now_ms.saturating_add(AUTH_IN_FLIGHT_TTL_MS);
    if !entry.auth_event_ids.contains(&event_id) {
        if entry.auth_event_ids.len() >= 4 {
            entry.auth_event_ids.remove(0);
        }
        entry.auth_event_ids.push(event_id);
    }
}

/// Testable core: mark the relay in flight until `AUTH_IN_FLIGHT_TTL_MS`
/// after `now_ms`.
fn mark_auth_in_flight_at(relay_url: &RelayUrl, now_ms: u64) {
    let mut map = in_flight_map();
    let entry = map
        .entry(relay_url.clone())
        .or_insert_with(|| InFlightAuth {
            expires_at_ms: now_ms.saturating_add(AUTH_IN_FLIGHT_TTL_MS),
            auth_event_ids: Vec::new(),
        });
    entry.expires_at_ms = now_ms.saturating_add(AUTH_IN_FLIGHT_TTL_MS);
}

/// R9: clear in-flight AUTH ONLY when `event_id` matches a tracked NIP-42 AUTH
/// event signed for `relay_url`. Prevents unrelated publish `OK`s from
/// prematurely clearing the race guard while AUTH is still pending.
pub fn clear_auth_in_flight_for_event(relay_url: &RelayUrl, event_id: EventId) -> bool {
    let mut map = in_flight_map();
    let Some(entry) = map.get(relay_url) else {
        return false;
    };
    if entry.auth_event_ids.contains(&event_id) {
        map.remove(relay_url);
        return true;
    }
    false
}

/// R9: unconditionally clear any in-flight authentication entry for `relay_url`.
pub fn clear_auth_in_flight(relay_url: &RelayUrl) -> bool {
    in_flight_map().remove(relay_url).is_some()
}

/// R9: is an authentication for `relay_url` in flight (mark not expired)?
#[cfg(test)]
pub fn is_auth_in_flight(relay_url: &RelayUrl) -> bool {
    auth_in_flight_at(relay_url, clock_now_ms())
}

fn auth_in_flight_at(relay_url: &RelayUrl, now_ms: u64) -> bool {
    in_flight_map()
        .get(relay_url)
        .is_some_and(|entry| now_ms < entry.expires_at_ms)
}

/// Drop every refusal stamp and in-flight authentication mark (R9). The
/// registry encodes the previous account's relay verdicts — a relay that
/// refused the last user (paywall, block) must not be skipped for the next
/// one, and vice versa. Call on login and logout
/// ([`reset_for_session`] does this plus the signer mirror).
pub fn clear_refusals() {
    REFUSALS.write().unwrap_or_else(|e| e.into_inner()).clear();
    in_flight_map().clear();
}

/// Session boundary hook (R9): forget the previous account's relay refusals
/// and mirror the new signer state. `true` when a signer just attached
/// (login), `false` when it detached (logout / read-only).
pub fn reset_for_session(has_signer: bool) {
    clear_refusals();
    clear_rate_limits();
    clear_learned_capabilities();
    set_auth_available(has_signer);
}

/// Learned per-relay refusal hints (e.g. max filter limit or required NIP-13
/// PoW difficulty reported via machine-readable `CLOSED`/`OK` reasons).
/// Bounded by TTL and cleared on session change so transient rejections never
/// permanently ban a relay.
#[derive(Clone, Debug, Default)]
pub struct LearnedRelayHints {
    pub max_filter_limit: Option<usize>,
    pub min_pow_difficulty: Option<u8>,
    pub expires_at_ms: u64,
}

static LEARNED_HINTS: LazyLock<Mutex<HashMap<RelayUrl, LearnedRelayHints>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn clear_learned_capabilities() {
    LEARNED_HINTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Whether a relay `OK`/`CLOSED` message indicates a NIP-13 proof-of-work
/// refusal (e.g. `pow: difficulty 16 is less than 20`).
pub fn is_pow_rejection_message(message: &str) -> bool {
    let lower = message.trim().to_ascii_lowercase();
    lower.starts_with("pow:") || lower.contains(" pow:") || lower.contains("proof of work")
}

/// Extract a required NIP-13 PoW difficulty (in leading zero bits, `1..=64`)
/// from a relay `pow:` refusal message when the relay specifies a threshold.
pub fn parse_pow_difficulty_from_message(message: &str) -> Option<u8> {
    if !is_pow_rejection_message(message) {
        return None;
    }
    let lower = message.trim().to_ascii_lowercase();
    for marker in [
        "less than ",
        "at least ",
        "minimum ",
        "min ",
        "require ",
        "required ",
        "difficulty ",
        "pow: ",
        "pow:",
    ] {
        if let Some(idx) = lower.rfind(marker) {
            let tail = &lower[idx + marker.len()..];
            let digits: String = tail
                .chars()
                .skip_while(|c| !c.is_ascii_digit())
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(bits) = digits.parse::<u8>()
                && (1..=64).contains(&bits)
            {
                return Some(bits);
            }
        }
    }
    lower
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|tok| tok.parse::<u8>().ok())
        .filter(|bits| (1..=64).contains(bits))
        .max()
}

/// Record a learned relay limit, PoW requirement, or rate-limit hint from a
/// `CLOSED` or `OK` error message when a recognizable pattern appears.
pub fn record_learned_hint_from_message(relay_url: &RelayUrl, message: &str) {
    let lower = message.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return;
    }
    let is_rate_limited =
        lower.contains("rate-limited") || lower.contains("too fast") || lower.contains("rate limit");
    let is_limit_too_high = lower.contains("limit too high") || lower.contains("max limit");
    let learned_pow = parse_pow_difficulty_from_message(message);
    if is_limit_too_high || learned_pow.is_some() {
        let now_ms = clock_now_ms();
        let mut map = LEARNED_HINTS.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, h| h.expires_at_ms > now_ms);
        let entry = map.entry(relay_url.clone()).or_default();
        if is_limit_too_high {
            entry.max_filter_limit = Some(entry.max_filter_limit.map_or(200, |cur| cur.min(200)));
        }
        if let Some(bits) = learned_pow {
            entry.min_pow_difficulty = Some(entry.min_pow_difficulty.map_or(bits, |cur| cur.max(bits)));
        }
        entry.expires_at_ms = now_ms.saturating_add(REFUSAL_TTL_MS);
    }
    if is_rate_limited {
        record_rate_limit(relay_url, DEFAULT_RATE_LIMIT_COOLDOWN_MS);
    }
}

/// Return any learned max filter limit for `relay_url` if still within TTL.
pub fn learned_max_limit(relay_url: &RelayUrl) -> Option<usize> {
    let now_ms = clock_now_ms();
    LEARNED_HINTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(relay_url)
        .filter(|h| h.expires_at_ms > now_ms)
        .and_then(|h| h.max_filter_limit)
}

/// Return any learned minimum NIP-13 PoW difficulty for `relay_url` if still within TTL.
pub fn learned_min_pow_difficulty(relay_url: &RelayUrl) -> Option<u8> {
    let now_ms = clock_now_ms();
    LEARNED_HINTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(relay_url)
        .filter(|h| h.expires_at_ms > now_ms)
        .and_then(|h| h.min_pow_difficulty)
}

/// Filter `relays` to omit currently refused or rate-limited relays whenever at
/// least one healthy relay remains.
///
/// Fail-closed guarantee: if ALL candidate relays are currently rate-limited
/// (and not structurally refused), returns the single relay with the shortest
/// remaining rate-limit cooldown rather than an empty list so targeted callers
/// never degrade to public relays or return blank screens.
pub fn filter_available_relays(relays: Vec<RelayUrl>) -> Vec<RelayUrl> {
    if relays.is_empty() {
        return relays;
    }
    let available: Vec<RelayUrl> = relays
        .iter()
        .filter(|u| !is_recently_refused(u) && !is_rate_limited(u))
        .cloned()
        .collect();
    if !available.is_empty() {
        return available;
    }
    // Every candidate is either refused or rate-limited: prefer the
    // non-refused relay with the shortest remaining rate-limit cooldown.
    if let Some(best) = relays
        .into_iter()
        .filter(|u| !is_recently_refused(u))
        .min_by_key(rate_limit_remaining_ms)
    {
        return vec![best];
    }
    Vec::new()
}

/// Default cooldown (ms) when a relay answers `rate-limited:`.
pub const DEFAULT_RATE_LIMIT_COOLDOWN_MS: u64 = 15_000;

/// Per-relay rate-limit cooldown gate (`relay_url -> unblock_at_ms`).
/// Runtime-free so both the notification dispatcher and the publish queue can
/// update and consult it without touching Dioxus signals.
static RATE_LIMIT_UNTIL: LazyLock<Mutex<HashMap<RelayUrl, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn rate_limit_map() -> std::sync::MutexGuard<'static, HashMap<RelayUrl, u64>> {
    RATE_LIMIT_UNTIL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Record a rate-limit cooldown for `relay_url`.
pub fn record_rate_limit(relay_url: &RelayUrl, cooldown_ms: u64) {
    let now_ms = clock_now_ms();
    let until = now_ms.saturating_add(cooldown_ms.max(1_000));
    let mut map = rate_limit_map();
    map.retain(|_, exp| *exp > now_ms);
    map.entry(relay_url.clone())
        .and_modify(|exp| {
            if until > *exp {
                *exp = until;
            }
        })
        .or_insert(until);
}

/// Remaining cooldown in milliseconds (0 if not rate-limited).
pub fn rate_limit_remaining_ms(relay_url: &RelayUrl) -> u64 {
    let now_ms = clock_now_ms();
    rate_limit_map()
        .get(relay_url)
        .map(|exp| exp.saturating_sub(now_ms))
        .unwrap_or(0)
}

/// Whether `relay_url` is currently inside a rate-limit cooldown window.
pub fn is_rate_limited(relay_url: &RelayUrl) -> bool {
    rate_limit_remaining_ms(relay_url) > 0
}

/// Clear a single relay's refusal entry (e.g. immediately after NIP-42 AUTH
/// succeeds on that relay so pending/re-issued subscriptions aren't skipped).
pub fn clear_relay_refusal(relay_url: &RelayUrl) {
    REFUSALS
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(relay_url);
}

/// Clear all per-relay rate-limit cooldowns.
pub fn clear_rate_limits() {
    rate_limit_map().clear();
}

/// How many transient-refusal hits within the TTL before the relay is
/// skipped for fetches.
const TRANSIENT_REFUSAL_STRIKES: u8 = 2;

struct RefusalEntry {
    stamp_ms: u64,
    reason: String,
    /// Hits within this entry's lifetime (resets when the entry prunes).
    strikes: u8,
    /// Whether any hit was structural (single-hit stamping).
    structural: bool,
}

/// Clock seam: production reads the platform clock; tests pin it (the
/// wasm clock path panics in native test runs). A nonzero `TEST_CLOCK`
/// short-circuits the platform call.
#[cfg(test)]
static TEST_CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn clock_now_ms() -> u64 {
    #[cfg(test)]
    {
        let pinned = TEST_CLOCK.load(std::sync::atomic::Ordering::Relaxed);
        if pinned != 0 {
            return pinned;
        }
    }
    crate::platform::timestamp::now_millis()
}

static REFUSALS: std::sync::LazyLock<RwLock<HashMap<RelayUrl, RefusalEntry>>> =
    std::sync::LazyLock::new(|| RwLock::new(HashMap::new()));

/// Stamp a relay as refused now (testable core: [`mark_refused_at`]).
pub fn mark_refused(relay_url: &RelayUrl, reason: &str) {
    mark_refused_at(relay_url, reason, crate::platform::timestamp::now_millis());
}

/// Testable stamp core: record the refusal at an explicit clock value.
///
/// R9: an `auth-required` refusal is NOT recorded while a signer is
/// attached and the relay's NIP-42 authentication is in flight — the REQ
/// raced the handshake and the SDK re-sends it after the `AUTH` `OK`.
fn mark_refused_at(relay_url: &RelayUrl, reason: &str, now_ms: u64) {
    if is_auth_required_refusal(reason) {
        if !should_stamp_auth_required(auth_available(), auth_in_flight_at(relay_url, now_ms)) {
            log::debug!(
                "Relay {relay_url} answered auth-required while its NIP-42 authentication is in flight — not stamping a refusal"
            );
            return;
        }
        if crate::stores::relay::auth_coordinator::has_pending_prompt(relay_url) {
            log::debug!(
                "Relay {relay_url} answered auth-required while an interactive NIP-42 prompt is pending — deferring refusal stamp"
            );
            return;
        }
    }
    let structural = is_structural_refusal(reason);
    let mut map = REFUSALS.write().unwrap_or_else(|e| e.into_inner());
    // Lazy prune: the map is tiny (bounded by pool size), but don't let
    // expired stamps accumulate across a long session.
    map.retain(|_, e| now_ms.saturating_sub(e.stamp_ms) < REFUSAL_TTL_MS);
    let re_stamp = map
        .get(relay_url)
        .is_some_and(|e| now_ms.saturating_sub(e.stamp_ms) < 1000);
    let entry = map.entry(relay_url.clone()).or_insert(RefusalEntry {
        stamp_ms: now_ms,
        reason: reason.to_string(),
        strikes: 0,
        structural,
    });
    entry.stamp_ms = now_ms;
    entry.reason = reason.to_string();
    entry.strikes = entry.strikes.saturating_add(1);
    entry.structural = entry.structural || structural;
    let effective = entry.structural || entry.strikes >= TRANSIENT_REFUSAL_STRIKES;
    // Log once per distinct refusal episode, not on every re-refusal
    // within the TTL window (a refused relay keeps answering our other
    // concurrent REQs with the same error).
    if !re_stamp {
        if effective {
            log::info!(
                "Relay {} refused a subscription (\"{}\") — skipping it for {}s",
                relay_url,
                reason.trim(),
                REFUSAL_TTL_MS / 1000
            );
        } else {
            // Transient shape, first hit: noted but NOT yet effective —
            // one "too many subscriptions" is usually our own
            // concurrency, not the relay refusing us.
            log::debug!(
                "Relay {} transient refusal #{} (\"{}\") — skipping after {} hits in the TTL window",
                relay_url,
                entry.strikes,
                reason.trim(),
                TRANSIENT_REFUSAL_STRIKES
            );
        }
    }
}

/// Whether `relay_url` refused a subscription within the TTL (and the
/// refusal is EFFECTIVE: structural, or transient with
/// [`TRANSIENT_REFUSAL_STRIKES`] hits).
pub fn is_recently_refused(relay_url: &RelayUrl) -> bool {
    let now_ms = clock_now_ms();
    REFUSALS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(relay_url)
        .is_some_and(|e| {
            now_ms.saturating_sub(e.stamp_ms) < REFUSAL_TTL_MS
                && (e.structural || e.strikes >= TRANSIENT_REFUSAL_STRIKES)
        })
}

/// Snapshot of every currently-effective refused relay (cursor
/// retention at the home feed's `retain_live` call site: refused relays
/// never left the pool, so their pagination cursor entries must survive
/// the connected-set prune — otherwise, once the refusal TTL lapses,
/// the relay re-arms at the global bound and re-fetches an
/// already-paged window. R2 review.)
pub fn recently_refused_urls() -> Vec<RelayUrl> {
    let now_ms = clock_now_ms();
    REFUSALS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|(_, e)| {
            now_ms.saturating_sub(e.stamp_ms) < REFUSAL_TTL_MS
                && (e.structural || e.strikes >= TRANSIENT_REFUSAL_STRIKES)
        })
        .map(|(url, _)| url.clone())
        .collect()
}

/// Split `urls` into `(ok, refused)` by refusal TTL — the fetch-path
/// filter helper. Order is preserved in both outputs.
pub fn partition_refused(
    urls: Vec<RelayUrl>,
) -> (Vec<RelayUrl>, Vec<RelayUrl>) {
    let mut ok = Vec::with_capacity(urls.len());
    let mut refused = Vec::new();
    for url in urls {
        if is_recently_refused(&url) {
            refused.push(url);
        } else {
            ok.push(url);
        }
    }
    (ok, refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The refusal registry and TEST_CLOCK are process-global: cargo runs
    /// unit tests on parallel threads, so every test here must hold this
    /// lock (added with the 2-strike tests — three clock-pinning tests
    /// racing made the suite non-deterministic).
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Hermetic setup: clear the global registry (refusals + in-flight
    /// auths) and unpin the clock — entries stamped by earlier tests would
    /// otherwise still be effective for this test's clock value.
    fn reset_for_test() {
        clear_refusals();
        set_auth_available(false);
        TEST_CLOCK.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    fn url(s: &str) -> RelayUrl {
        RelayUrl::parse(s).unwrap()
    }

    #[test]
    fn classifies_refusal_shapes() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        assert!(is_refusal_message("error: too many subscriptions"));
        assert!(is_refusal_message("ERROR: something broke"));
        assert!(is_refusal_message("auth-required: please auth"));
        assert!(is_refusal_message("Auth-Required"));
        assert!(is_refusal_message("blocked: policy"));
        assert!(is_refusal_message("sorry, too many subscriptions right now"));
        assert!(is_refusal_message("  error: leading whitespace\n"));
    }

    #[test]
    fn normal_closes_are_not_refusals() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        assert!(!is_refusal_message(""));
        assert!(!is_refusal_message("   "));
        assert!(!is_refusal_message("going offline"));
        assert!(!is_refusal_message("duplicate subscription 0x1234"));
        assert!(!is_refusal_message("error")); // no colon: avoid false hit
    }

    #[test]
    fn refused_within_ttl_then_expires() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        let relay = url("wss://refused.example.com");
        mark_refused_at(&relay, "error: too many subscriptions", 10_000);
        // Fresh stamp: refused at now=10_000+ε … but is_recently_refused
        // uses the real clock, so drive the stamp-relative checks through
        // partition at a controlled "now" instead: re-stamp near t0 and
        // check TTL math directly via a second stamp far in the future.
        assert!(REFUSALS
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&relay));
        // Expire it by stamping at a much later clock value then verifying
        // the prune on the NEXT write drops it.
        let later = 10_000 + REFUSAL_TTL_MS + 1;
        mark_refused_at(&url("wss://other.example.com"), "blocked: x", later);
        assert!(!REFUSALS
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&relay));
    }

    #[test]
    fn partition_splits_by_ttl() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        // Pin the clock (see clock_now_ms): deterministic TTL check without
        // the platform clock, which panics off-web in native test runs.
        // Only this module's tests read it, so there is no cross-test race.
        TEST_CLOCK.store(500_000, std::sync::atomic::Ordering::Relaxed);
        let refused = url("wss://skip-me.example.com");
        let ok = url("wss://keep-me.example.com");
        // Structural refusal (blocked:) stamps on the FIRST hit.
        mark_refused_at(&refused, "blocked: policy", 499_900);
        let (kept, skipped) = partition_refused(vec![ok.clone(), refused]);
        assert_eq!(kept, vec![ok]);
        assert_eq!(skipped.len(), 1);
        TEST_CLOCK.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// R2 review: a single TRANSIENT refusal (generic `error:*`, "too
    /// many subscriptions" — frequently our own concurrency against the
    /// relay) must NOT skip the relay; a second hit within the TTL
    /// window makes it effective.
    #[test]
    fn transient_refusal_requires_two_strikes() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        TEST_CLOCK.store(500_000, std::sync::atomic::Ordering::Relaxed);
        let relay = url("wss://transient.example.com");
        // First transient hit: noted, not effective.
        mark_refused_at(&relay, "error: too many subscriptions", 499_900);
        assert!(!is_recently_refused(&relay));
        assert!(recently_refused_urls().is_empty());
        let (kept, skipped) = partition_refused(vec![relay.clone()]);
        assert_eq!(kept, vec![relay.clone()]);
        assert!(skipped.is_empty());
        // Second hit (still inside the TTL window): effective.
        mark_refused_at(&relay, "error: too many subscriptions", 500_100);
        assert!(is_recently_refused(&relay));
        assert_eq!(recently_refused_urls(), vec![relay.clone()]);
        let (kept, skipped) = partition_refused(vec![relay.clone()]);
        assert!(kept.is_empty());
        assert_eq!(skipped, vec![relay]);
        TEST_CLOCK.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// Structural refusals (auth-required / blocked) stamp immediately.
    #[test]
    fn structural_refusal_stamps_on_first_hit() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        TEST_CLOCK.store(500_000, std::sync::atomic::Ordering::Relaxed);
        let auth = url("wss://auth.example.com");
        mark_refused_at(&auth, "auth-required: please auth", 499_950);
        assert!(is_recently_refused(&auth));
        TEST_CLOCK.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    // ---- R9: auth-required vs an in-flight NIP-42 authentication ----

    #[test]
    fn auth_required_stamp_decision() {
        // Signed out: nothing will change, the refusal is real.
        assert!(should_stamp_auth_required(false, false));
        assert!(should_stamp_auth_required(false, true));
        // Signed in, no auth in flight: the relay refuses an at-rest client.
        assert!(should_stamp_auth_required(true, false));
        // Signed in and mid-handshake: the REQ raced the AUTH challenge.
        assert!(!should_stamp_auth_required(true, true));
        // The NIP-42 gate is the only structural refusal the decision covers.
        assert!(is_auth_required_refusal("Auth-Required: please auth"));
        assert!(!is_auth_required_refusal("blocked: policy"));
        assert!(!is_auth_required_refusal("error: too many subscriptions"));
    }

    /// R9 regression: with a signer attached and the relay's authentication
    /// in flight, an `auth-required` CLOSED must NOT bench the relay; the
    /// same CLOSED stamps once the auth is over (or when signed out).
    #[test]
    fn auth_required_not_stamped_while_auth_in_flight() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        TEST_CLOCK.store(500_000, std::sync::atomic::Ordering::Relaxed);
        let relay = url("wss://auth-race.example.com");
        set_auth_available(true);
        mark_auth_in_flight_at(&relay, 499_900);
        assert!(is_auth_in_flight(&relay));

        mark_refused_at(&relay, "auth-required: please auth", 500_000);
        assert!(
            !is_recently_refused(&relay),
            "auth-required during the NIP-42 handshake is a race, not a refusal"
        );
        assert!(!REFUSALS.read().unwrap_or_else(|e| e.into_inner()).contains_key(&relay));

        // Auth concluded and the relay STILL refuses: now it is a refusal.
        clear_auth_in_flight(&relay);
        assert!(!is_auth_in_flight(&relay));
        mark_refused_at(&relay, "auth-required: please auth", 500_100);
        assert!(is_recently_refused(&relay));
        TEST_CLOCK.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// Signed out there is no authenticator: an `auth-required` CLOSED is
    /// final even if a (stale) in-flight mark exists.
    #[test]
    fn auth_required_stamps_when_signed_out_regardless_of_in_flight_mark() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        TEST_CLOCK.store(500_000, std::sync::atomic::Ordering::Relaxed);
        let relay = url("wss://auth-signed-out.example.com");
        set_auth_available(false);
        mark_auth_in_flight_at(&relay, 499_900);
        mark_refused_at(&relay, "auth-required: please auth", 500_000);
        assert!(is_recently_refused(&relay));
        TEST_CLOCK.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// A block is final: `blocked:` stamps even mid-authentication.
    #[test]
    fn blocked_stamps_even_while_auth_in_flight() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        TEST_CLOCK.store(500_000, std::sync::atomic::Ordering::Relaxed);
        let relay = url("wss://blocked.example.com");
        set_auth_available(true);
        mark_auth_in_flight_at(&relay, 499_900);
        mark_refused_at(&relay, "blocked: policy", 500_000);
        assert!(is_recently_refused(&relay));
        // Transient refusals are untouched by the R9 gate as well.
        let other = url("wss://transient-auth.example.com");
        mark_auth_in_flight_at(&other, 499_900);
        mark_refused_at(&other, "error: too many subscriptions", 500_000);
        assert!(!is_recently_refused(&other), "still needs the 2nd strike");
        TEST_CLOCK.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// The in-flight mark expires: a relay that never `OK`s its AUTH event
    /// must not suppress `auth-required` stamps forever.
    #[test]
    fn in_flight_mark_expires() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        let relay = url("wss://stuck-auth.example.com");
        set_auth_available(true);
        mark_auth_in_flight_at(&relay, 10_000);
        assert!(auth_in_flight_at(&relay, 10_000 + AUTH_IN_FLIGHT_TTL_MS - 1));
        assert!(!auth_in_flight_at(&relay, 10_000 + AUTH_IN_FLIGHT_TTL_MS));
        // Re-challenging extends it.
        mark_auth_in_flight_at(&relay, 10_000 + AUTH_IN_FLIGHT_TTL_MS);
        assert!(auth_in_flight_at(&relay, 10_000 + 2 * AUTH_IN_FLIGHT_TTL_MS - 1));
        // And the suppression ends with it.
        mark_refused_at(
            &relay,
            "auth-required: please auth",
            10_000 + 2 * AUTH_IN_FLIGHT_TTL_MS,
        );
        assert!(is_recently_refused_at(&relay, 10_000 + 2 * AUTH_IN_FLIGHT_TTL_MS));
    }

    /// Session boundary: refusals and in-flight marks are per account.
    #[test]
    fn clear_refusals_and_reset_for_session() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        TEST_CLOCK.store(500_000, std::sync::atomic::Ordering::Relaxed);
        let a = url("wss://a.example.com");
        let b = url("wss://b.example.com");
        set_auth_available(true);
        mark_auth_in_flight_at(&b, 499_900);
        mark_refused_at(&a, "blocked: x", 499_900);
        assert!(is_recently_refused(&a));
        assert!(is_auth_in_flight(&b));

        clear_refusals();
        assert!(!is_recently_refused(&a));
        assert!(!is_auth_in_flight(&b));

        // `reset_for_session` = clear + mirror the new signer state.
        mark_refused_at(&a, "blocked: x", 499_950);
        mark_auth_in_flight_at(&b, 499_950);
        reset_for_session(false);
        assert!(!is_recently_refused(&a));
        assert!(!is_auth_in_flight(&b));
        // Signed-out mirror: an in-flight mark never suppresses a stamp.
        mark_auth_in_flight_at(&b, 499_980);
        mark_refused_at(&b, "auth-required: x", 499_990);
        assert!(is_recently_refused(&b));
        reset_for_session(true);
        assert!(!is_recently_refused(&b), "login clears the previous account's verdicts");
        // Signed-in mirror: the suppression is armed again.
        mark_auth_in_flight_at(&b, 499_995);
        mark_refused_at(&b, "auth-required: x", 500_000);
        assert!(!is_recently_refused(&b));
        TEST_CLOCK.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    #[test]
    fn rate_limit_gate_tracks_cooldown_and_clears_on_session_reset() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        clear_rate_limits();
        TEST_CLOCK.store(500_000, std::sync::atomic::Ordering::Relaxed);
        let relay = url("wss://rate-limited.example.com");
        assert!(!is_rate_limited(&relay));
        assert_eq!(rate_limit_remaining_ms(&relay), 0);

        record_rate_limit(&relay, 10_000);
        assert!(is_rate_limited(&relay));
        assert_eq!(rate_limit_remaining_ms(&relay), 10_000);

        TEST_CLOCK.store(510_000, std::sync::atomic::Ordering::Relaxed);
        assert!(!is_rate_limited(&relay));

        record_rate_limit(&relay, 10_000);
        assert!(is_rate_limited(&relay));
        reset_for_session(false);
        assert!(!is_rate_limited(&relay));
        TEST_CLOCK.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    fn is_recently_refused_at(relay_url: &RelayUrl, now_ms: u64) -> bool {
        REFUSALS
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(relay_url)
            .is_some_and(|e| {
                now_ms.saturating_sub(e.stamp_ms) < REFUSAL_TTL_MS
                    && (e.structural || e.strikes >= TRANSIENT_REFUSAL_STRIKES)
            })
    }
}
