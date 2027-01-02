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

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, RwLock};

use nostr::event::EventId;
use nostr::filter::Filter;
use nostr::types::url::RelayUrl;

/// How long a refusal stamp keeps a relay out of fetch targets.
pub const REFUSAL_TTL_MS: u64 = 3 * 60 * 1000;

/// How long learned relay limits and disallowed kinds stay cached before expiring.
pub const LEARNED_HINTS_TTL_MS: u64 = 15 * 60 * 1000;

/// Maximum number of distinct relays tracked in the learned hints LRU map.
pub const MAX_TRACKED_HINT_RELAYS: usize = 256;

/// Maximum number of disallowed kinds tracked per relay.
pub const MAX_DISALLOWED_KINDS_PER_RELAY: usize = 64;

/// Maximum rate-limit cooldown accepted from a relay `retry-after` hint (5 min).
pub const MAX_RATE_LIMIT_COOLDOWN_MS: u64 = 5 * 60 * 1000;

/// Minimum per-lane rate-limit cooldown (100ms).
pub const MIN_LANE_COOLDOWN_MS: u64 = 100;

/// How long an authentication-in-flight mark suppresses `auth-required`
/// stamps when no completion is ever observed (the SDK's auth handshake
/// waits 10s for the `OK`; an external signer may take longer). Bounds the
/// damage of a missed [`clear_auth_in_flight`] to a relay re-challenging.
pub const AUTH_IN_FLIGHT_TTL_MS: u64 = 30_000;

/// Command lane for per-relay rate-limit pacing so an `EVENT` rate-limit never
/// stalls `REQ` fetches or `COUNT` queries (and vice versa).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommandLane {
    Req,
    Event,
    Count,
}

impl CommandLane {
    const ALL: [Self; 3] = [Self::Req, Self::Event, Self::Count];
}

/// Summary of adaptive hints extracted from a relay `CLOSED`, `OK`, or `NOTICE` frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelayFeedbackOutcome {
    pub retry_after_ms: Option<u64>,
    pub rate_limited: bool,
    pub max_limit: Option<usize>,
    pub max_filters: Option<usize>,
    pub min_pow_difficulty: Option<u8>,
    pub disallowed_kinds: Vec<u16>,
}

impl RelayFeedbackOutcome {
    /// True when the relay rejected only a query shape, kind, or pacing window
    /// that the client can immediately adapt to (without benching the whole
    /// relay for 3 minutes).
    pub fn is_adaptable_only(&self) -> bool {
        self.rate_limited
            || self.retry_after_ms.is_some()
            || self.max_limit.is_some()
            || self.max_filters.is_some()
            || self.min_pow_difficulty.is_some()
            || !self.disallowed_kinds.is_empty()
    }
}

/// Canonical normalized map key for relay hint and rate-limit tables so
/// `"wss://relay.example"` and `"wss://relay.example/"` always share state.
fn relay_hint_key(url: &str) -> String {
    crate::services::admission_policy::relay_key(url)
}

/// Classify a `CLOSED` message as a fetch refusal (vs a normal close ack).
///
/// Covers both NIP-01 machine-readable prefixed frames (`error:`,
/// `auth-required:`, `blocked:`, `restricted:`, `payment-required:`) and
/// unprefixed real-world refusal frames (`unauthorized`, `access denied`,
/// `too many subscriptions`, `too many concurrent`, `overloaded`, etc.).
///
/// Case-insensitive; deliberately avoids matching routine close reasons
/// ("going offline", "", "duplicate subscription").
pub fn is_refusal_message(message: &str) -> bool {
    let m = message.trim().to_ascii_lowercase();
    if m.is_empty() {
        return false;
    }
    is_structural_refusal(&m)
        || m.starts_with("error:")
        || m.contains("too many subscriptions")
        || m.contains("too many concurrent")
        || m.contains("max subscriptions")
        || m.contains("subscription limit")
        || m.contains("subscription refused")
        || m.contains("overloaded")
        || m.contains("server busy")
        || m.contains("service unavailable")
}

/// Structural refusals (R2 review): the relay genuinely will not serve
/// us (paywall/auth gate, pubkey/IP block, restricted access, unprefixed
/// authorization/membership denial) — a single `CLOSED` is proof, so these
/// stamp the skip-list immediately. Everything else (generic `error:*`,
/// "too many subscriptions") is TRANSIENT and requires
/// [`TRANSIENT_REFUSAL_STRIKES`] hits within the TTL before the relay is
/// skipped for user-facing fetches.
pub fn is_structural_refusal(message: &str) -> bool {
    let m = message.trim().to_ascii_lowercase();
    if m.is_empty() {
        return false;
    }
    m.starts_with("auth-required")
        || m.starts_with("blocked:")
        || m.starts_with("restricted:")
        || m.starts_with("payment-required")
        || m.contains("auth-required")
        || m.contains("payment required")
        || m.contains("unauthorized")
        || m.contains("not authorized")
        || m.contains("access denied")
        || m.contains("membership required")
        || m.contains("not a member")
        || m.contains("pubkey is banned")
        || m.contains("you are banned")
        || m.contains("ip is banned")
        || m.contains("permanently banned")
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

/// Learned per-relay refusal hints (e.g. dynamic `max_limit`, `max_filters`,
/// `disallowed_kinds`, or required NIP-13 PoW difficulty reported via NIP-11,
/// `CLOSED`, `OK`, or `NOTICE`).
/// Bounded by LRU capacity and TTL, and cleared on session change so stale
/// rejections never permanently alter relay routing.
#[derive(Clone, Debug, Default)]
pub struct LearnedRelayHints {
    pub max_filter_limit: Option<usize>,
    pub max_filters: Option<usize>,
    pub min_pow_difficulty: Option<u8>,
    pub disallowed_kinds: HashSet<u16>,
    pub expires_at_ms: u64,
    pub last_seen_ms: u64,
}

static LEARNED_HINTS: LazyLock<Mutex<HashMap<String, LearnedRelayHints>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn clear_learned_capabilities() {
    LEARNED_HINTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

fn prune_and_evict_hints(map: &mut HashMap<String, LearnedRelayHints>, now_ms: u64) {
    map.retain(|_, h| h.expires_at_ms > now_ms);
    while map.len() >= MAX_TRACKED_HINT_RELAYS {
        let oldest = map
            .iter()
            .min_by_key(|(_, h)| h.last_seen_ms)
            .map(|(k, _)| k.clone());
        if let Some(key) = oldest {
            map.remove(&key);
        } else {
            break;
        }
    }
}

/// Parse a NIP-01 trailing `retry-after <ms>` (or `retry after <n>ms`/`<n>s`,
/// `retry_after=<ms>`, `retry in <n>s`) pacing hint from a relay message.
pub fn parse_retry_after_ms(message: &str) -> Option<u64> {
    let lower = message.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let markers: &[(&str, bool)] = &[
        ("retry-after", true),
        ("retry_after", true),
        ("retry after", true),
        ("retry in", false),
        ("try again in", false),
        ("wait ", false),
    ];
    for &(marker, allow_bare_ms) in markers {
        if let Some(idx) = lower.rfind(marker) {
            let mut tail = &lower[idx + marker.len()..];
            tail = tail.trim_start_matches(|c: char| {
                c.is_ascii_whitespace() || c == ':' || c == '=' || c == '('
            });
            let digit_len = tail.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digit_len == 0 {
                continue;
            }
            let Ok(value) = tail[..digit_len].parse::<u64>() else {
                continue;
            };
            if value == 0 {
                continue;
            }
            let after_digits = tail[digit_len..].trim_start();
            let unit: String = after_digits
                .chars()
                .take_while(|c| c.is_ascii_alphabetic())
                .collect();
            let ms = match unit.as_str() {
                "ms" | "msec" | "msecs" | "millisecond" | "milliseconds" => value,
                "s" | "sec" | "secs" | "second" | "seconds" => value.saturating_mul(1_000),
                "m" | "min" | "mins" | "minute" | "minutes" => value.saturating_mul(60_000),
                _ if allow_bare_ms => value,
                _ => continue,
            };
            if ms > 0 {
                return Some(ms.min(MAX_RATE_LIMIT_COOLDOWN_MS));
            }
        }
    }
    None
}

/// Extract a leading positive `usize` from `tail` allowing short filler words
/// (`is`, `of`, `max`, `maximum`, `at`, `most`, `to`, `<=`, `:`, `=`, `(`).
fn extract_cap_number(tail: &str, max_allowed: usize) -> Option<usize> {
    let mut scanned_tokens = 0usize;
    for raw in tail.split(|c: char| {
        c.is_ascii_whitespace()
            || matches!(c, ':' | '=' | '(' | ')' | '[' | ']' | ',' | ';' | '<' | '>')
    }) {
        let tok = raw.trim_matches('.');
        if tok.is_empty() {
            continue;
        }
        scanned_tokens += 1;
        if scanned_tokens > 6 {
            break;
        }
        if let Ok(n) = tok.parse::<usize>() {
            if (1..=max_allowed).contains(&n) {
                return Some(n);
            }
            return None;
        }
        if !matches!(
            tok,
            "is" | "of" | "max" | "maximum" | "at" | "most" | "to" | "be" | "limit" | "allowed"
                | "capped" | "exceed" | "exceeds" | "cannot" | "must" | "high" | "filters"
                | "filter"
        ) {
            break;
        }
    }
    None
}

/// Extract a relay-reported `max_limit` from a `CLOSED`, `OK`, or `NOTICE` message.
/// Returns the exact reported value when present, falling back to `200` only when
/// the relay explicitly signals `limit too high` / `max limit` without a number.
pub fn parse_max_limit_from_message(message: &str) -> Option<usize> {
    let lower = message.trim().to_ascii_lowercase();
    if lower.is_empty() || !lower.contains("limit") {
        return None;
    }
    // Avoid confusing rate/subscription/filter/message-length limits with filter `limit`.
    let mentions_explicit_limit = lower.contains("max_limit")
        || lower.contains("max limit")
        || lower.contains("maximum limit")
        || lower.contains("limit too high")
        || lower.contains("limit must")
        || lower.contains("limit cannot exceed")
        || lower.contains("limit exceeds")
        || lower.contains("limit capped");
    if !mentions_explicit_limit {
        return None;
    }
    for marker in [
        "max_limit",
        "max limit",
        "maximum limit",
        "limit capped",
        "limit cannot exceed",
        "limit exceeds",
        "limit must",
        "limit too high",
    ] {
        if let Some(idx) = lower.rfind(marker) {
            let tail = &lower[idx + marker.len()..];
            if let Some(n) = extract_cap_number(tail, 50_000) {
                return Some(n);
            }
        }
    }
    if lower.contains("limit too high")
        || lower.contains("max_limit")
        || lower.contains("max limit")
    {
        return Some(200);
    }
    None
}

/// Extract a relay-reported `max_filters` cap from a `CLOSED` or `NOTICE` message.
/// Returns the exact reported value when present, falling back to `4` when a relay
/// sends `too many filters` without specifying a concrete maximum.
pub fn parse_max_filters_from_message(message: &str) -> Option<usize> {
    let lower = message.trim().to_ascii_lowercase();
    if lower.is_empty() || !lower.contains("filter") {
        return None;
    }
    for marker in [
        "max_filters",
        "max filters",
        "maximum filters",
        "filter limit",
        "filters limit",
        "filters must",
        "too many filters",
    ] {
        if let Some(idx) = lower.rfind(marker) {
            let tail = &lower[idx + marker.len()..];
            if let Some(n) = extract_cap_number(tail, 1_000) {
                return Some(n);
            }
        }
    }
    // Handle "<cap word> <N> filters" phrasing (e.g. "maximum 5 filters", "at most 4 filters",
    // "more than 10 filters", "limit of 3 filters").
    let tokens: Vec<&str> = lower
        .split(|c: char| {
            c.is_ascii_whitespace()
                || matches!(c, ':' | '=' | '(' | ')' | '[' | ']' | ',' | ';' | '.')
        })
        .filter(|t| !t.is_empty())
        .collect();
    for (idx, tok) in tokens.iter().enumerate() {
        if (*tok == "filters" || *tok == "filter")
            && idx >= 2
            && let Ok(n) = tokens[idx - 1].parse::<usize>()
            && (1..=1_000).contains(&n)
            && matches!(
                tokens[idx - 2],
                "max" | "maximum" | "most" | "than" | "exceeds" | "exceed" | "of" | "to" | "only"
                    | "<="
            )
        {
            return Some(n);
        }
    }
    if lower.contains("too many filters")
        || lower.contains("max_filters")
        || lower.contains("max filters")
    {
        return Some(4);
    }
    None
}

/// Extract explicitly rejected event kind numbers from a `CLOSED`, `OK`, or `NOTICE`
/// kind-rejection message (e.g. `blocked: kind 1059 not allowed`, `unsupported kind: 30078`,
/// `kinds [4, 1059] not supported`).
pub fn parse_disallowed_kinds_from_message(message: &str) -> Vec<u16> {
    let lower = message.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return Vec::new();
    }
    let has_rejection_cue = [
        "not allowed",
        "disallowed",
        "unsupported",
        "not supported",
        "forbidden",
        "blocked",
        "rejected",
        "not accepted",
        "prohibited",
        "denied",
        "cannot store",
        "cannot accept",
        "disabled",
        "refused",
        "invalid kind",
        "bad kind",
    ]
    .iter()
    .any(|cue| lower.contains(cue));
    if !has_rejection_cue {
        return Vec::new();
    }

    let mut out = Vec::new();
    let bytes = lower.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let rest = &lower[i..];
        let matched_len = if rest.starts_with("kinds") {
            5
        } else if rest.starts_with("kind") {
            4
        } else {
            0
        };
        if matched_len > 0 {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let after_idx = i + matched_len;
            let next_ok = after_idx >= bytes.len()
                || !bytes[after_idx].is_ascii_alphabetic();
            if prev_ok && next_ok {
                let mut cursor = &lower[after_idx..];
                cursor = cursor.trim_start_matches(|c: char| {
                    c.is_ascii_whitespace() || matches!(c, ':' | '=' | '[' | '(' | '#')
                });
                loop {
                    let digit_len = cursor.bytes().take_while(|b| b.is_ascii_digit()).count();
                    if digit_len == 0 {
                        break;
                    }
                    if let Ok(kind_num) = cursor[..digit_len].parse::<u16>()
                        && !out.contains(&kind_num)
                    {
                        out.push(kind_num);
                    }
                    cursor = &cursor[digit_len..];
                    // Allow list separators between multiple kinds (`4, 1059`, `4 and 1059`).
                    let trimmed = cursor.trim_start_matches(|c: char| {
                        c.is_ascii_whitespace() || matches!(c, ',' | '/')
                    });
                    if let Some(after_conj) = trimmed
                        .strip_prefix("and ")
                        .or_else(|| trimmed.strip_prefix("or "))
                    {
                        cursor = after_conj.trim_start();
                        continue;
                    }
                    if trimmed.len() != cursor.len()
                        && trimmed.starts_with(|c: char| c.is_ascii_digit())
                    {
                        cursor = trimmed;
                        continue;
                    }
                    break;
                }
                i = after_idx;
                continue;
            }
        }
        i += 1;
    }
    out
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

/// Record relay-advertised NIP-11 `limitation.max_limit` / `limitation.max_filters`
/// into the runtime-free learned hints table so `split_filters_for_relay` and
/// background threads respect NIP-11 limits immediately.
pub fn record_nip11_limits(
    relay_url: &RelayUrl,
    max_limit: Option<usize>,
    max_filters: Option<usize>,
) {
    let max_limit = max_limit.filter(|&n| n > 0);
    let max_filters = max_filters.filter(|&n| n > 0);
    if max_limit.is_none() && max_filters.is_none() {
        return;
    }
    let now_ms = clock_now_ms();
    let key = relay_hint_key(relay_url.as_str());
    let mut map = LEARNED_HINTS.lock().unwrap_or_else(|e| e.into_inner());
    prune_and_evict_hints(&mut map, now_ms);
    let entry = map.entry(key).or_default();
    if let Some(lim) = max_limit {
        entry.max_filter_limit = Some(entry.max_filter_limit.map_or(lim, |cur| cur.min(lim)));
    }
    if let Some(mf) = max_filters {
        entry.max_filters = Some(entry.max_filters.map_or(mf, |cur| cur.min(mf)));
    }
    entry.last_seen_ms = now_ms;
    entry.expires_at_ms = now_ms.saturating_add(LEARNED_HINTS_TTL_MS);
}

/// Record adaptive hints from a `CLOSED`, `OK`, or `NOTICE` relay message scoped
/// to a specific [`CommandLane`].
pub fn record_relay_feedback(
    relay_url: &RelayUrl,
    lane: CommandLane,
    message: &str,
) -> RelayFeedbackOutcome {
    let lower = message.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return RelayFeedbackOutcome::default();
    }
    let retry_after_ms = parse_retry_after_ms(message);
    let rate_limited = retry_after_ms.is_some()
        || lower.contains("rate-limited")
        || lower.contains("rate limit")
        || lower.contains("too fast")
        || lower.contains("slow down")
        || lower.contains("too many requests");
    let max_limit = parse_max_limit_from_message(message);
    let max_filters = parse_max_filters_from_message(message);
    let min_pow_difficulty = parse_pow_difficulty_from_message(message);
    let disallowed_kinds = parse_disallowed_kinds_from_message(message);

    if max_limit.is_some()
        || max_filters.is_some()
        || min_pow_difficulty.is_some()
        || !disallowed_kinds.is_empty()
    {
        let now_ms = clock_now_ms();
        let key = relay_hint_key(relay_url.as_str());
        let mut map = LEARNED_HINTS.lock().unwrap_or_else(|e| e.into_inner());
        prune_and_evict_hints(&mut map, now_ms);
        let entry = map.entry(key).or_default();
        if let Some(lim) = max_limit {
            entry.max_filter_limit = Some(entry.max_filter_limit.map_or(lim, |cur| cur.min(lim)));
        }
        if let Some(mf) = max_filters {
            entry.max_filters = Some(entry.max_filters.map_or(mf, |cur| cur.min(mf)));
        }
        if let Some(bits) = min_pow_difficulty {
            entry.min_pow_difficulty = Some(entry.min_pow_difficulty.map_or(bits, |cur| cur.max(bits)));
        }
        for kind in &disallowed_kinds {
            if entry.disallowed_kinds.len() < MAX_DISALLOWED_KINDS_PER_RELAY {
                entry.disallowed_kinds.insert(*kind);
            }
        }
        entry.last_seen_ms = now_ms;
        entry.expires_at_ms = now_ms.saturating_add(LEARNED_HINTS_TTL_MS);
    }

    if rate_limited {
        let cooldown = retry_after_ms.unwrap_or(DEFAULT_RATE_LIMIT_COOLDOWN_MS);
        record_lane_rate_limit(relay_url, lane, cooldown);
    }

    RelayFeedbackOutcome {
        retry_after_ms,
        rate_limited,
        max_limit,
        max_filters,
        min_pow_difficulty,
        disallowed_kinds,
    }
}

/// Record adaptive hints from a relay `NOTICE` frame. Infers the target command
/// lane from the notice text (e.g. `count` -> `Count`, `event`/`publish` -> `Event`,
/// otherwise `Req`) and records dynamic limits, disallowed kinds, and `retry-after`.
pub fn record_notice_feedback(relay_url: &RelayUrl, message: &str) -> RelayFeedbackOutcome {
    let lower = message.trim().to_ascii_lowercase();
    let lane = if lower.contains("count") {
        CommandLane::Count
    } else if lower.contains("publish") || lower.contains("event rejected") || lower.contains("writing too fast") {
        CommandLane::Event
    } else {
        CommandLane::Req
    };
    record_relay_feedback(relay_url, lane, message)
}

/// Record a learned relay limit, PoW requirement, disallowed kind, or rate-limit
/// hint from a `CLOSED` or `OK` error message when a recognizable pattern appears.
pub fn record_learned_hint_from_message(relay_url: &RelayUrl, message: &str) {
    let _ = record_relay_feedback(relay_url, CommandLane::Req, message);
}

/// Return any learned max filter limit for `relay_url` if still within TTL.
pub fn learned_max_limit(relay_url: &RelayUrl) -> Option<usize> {
    let now_ms = clock_now_ms();
    let key = relay_hint_key(relay_url.as_str());
    LEARNED_HINTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .filter(|h| h.expires_at_ms > now_ms)
        .and_then(|h| h.max_filter_limit)
}

/// Return any learned max filter count per REQ (`max_filters`) for `relay_url`
/// if still within TTL.
pub fn learned_max_filters(relay_url: &RelayUrl) -> Option<usize> {
    let now_ms = clock_now_ms();
    let key = relay_hint_key(relay_url.as_str());
    LEARNED_HINTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .filter(|h| h.expires_at_ms > now_ms)
        .and_then(|h| h.max_filters)
}

/// Return the set of event kinds learned to be disallowed by `relay_url` if
/// still within TTL.
pub fn learned_disallowed_kinds(relay_url: &RelayUrl) -> HashSet<u16> {
    let now_ms = clock_now_ms();
    let key = relay_hint_key(relay_url.as_str());
    LEARNED_HINTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .filter(|h| h.expires_at_ms > now_ms)
        .map(|h| h.disallowed_kinds.clone())
        .unwrap_or_default()
}

/// Return any learned minimum NIP-13 PoW difficulty for `relay_url` if still within TTL.
pub fn learned_min_pow_difficulty(relay_url: &RelayUrl) -> Option<u8> {
    let now_ms = clock_now_ms();
    let key = relay_hint_key(relay_url.as_str());
    LEARNED_HINTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .filter(|h| h.expires_at_ms > now_ms)
        .and_then(|h| h.min_pow_difficulty)
}

/// Adapt `filters` for `relay_url` and split oversized batches into sibling REQs:
///
/// 1. Strips relay-learned `disallowed_kinds` from filters that carry an explicit
///    `kinds` list (dropping a filter completely only if every one of its kinds
///    was disallowed; wildcard filters without explicit `kinds` are preserved).
/// 2. Clamps each filter's `limit` to the relay's effective `max_limit` (tighter
///    of runtime-learned `max_filter_limit` and cached NIP-11 `limitation.max_limit`).
/// 3. Chunks the resulting filters into sibling `Vec<Filter>` batches respecting
///    the relay's learned `max_filters` cap.
pub fn split_filters_for_relay(relay_url: &str, filters: Vec<Filter>) -> Vec<Vec<Filter>> {
    if filters.is_empty() {
        return Vec::new();
    }
    let now_ms = clock_now_ms();
    let key = relay_hint_key(relay_url);
    let (learned_limit, learned_max_filters, disallowed) = {
        let map = LEARNED_HINTS.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(&key).filter(|h| h.expires_at_ms > now_ms) {
            Some(h) => (
                h.max_filter_limit,
                h.max_filters,
                h.disallowed_kinds.clone(),
            ),
            None => (None, None, HashSet::new()),
        }
    };

    let nip11_limit = if dioxus::core::Runtime::try_current().is_some() {
        RelayUrl::parse(relay_url)
            .ok()
            .and_then(|parsed| crate::stores::relay::nip11_info::effective_max_limit(&parsed))
    } else {
        None
    };
    let effective_limit = match (learned_limit, nip11_limit) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
    .filter(|&n| n > 0);

    let mut adapted = Vec::with_capacity(filters.len());
    for mut filter in filters {
        if !disallowed.is_empty()
            && let Some(ref mut kinds) = filter.kinds
            && !kinds.is_empty()
        {
            kinds.retain(|k| !disallowed.contains(&k.as_u16()));
            if kinds.is_empty() {
                continue;
            }
        }
        if let Some(cap) = effective_limit
            && let Some(lim) = filter.limit
            && lim > cap
        {
            filter.limit = Some(cap);
        }
        adapted.push(filter);
    }

    if adapted.is_empty() {
        return Vec::new();
    }

    match learned_max_filters.filter(|&n| n > 0) {
        Some(chunk_size) if adapted.len() > chunk_size => {
            adapted.chunks(chunk_size).map(|c| c.to_vec()).collect()
        }
        _ => vec![adapted],
    }
}

/// Filter `relays` for a specific [`CommandLane`] to omit currently refused or
/// lane-rate-limited relays whenever at least one healthy relay remains.
///
/// Fail-closed guarantee: if ALL candidate relays are currently rate-limited
/// on `lane` (and not structurally refused), returns the single relay with the
/// shortest remaining cooldown on `lane` rather than an empty list.
pub fn filter_available_relays_for_lane(
    relays: Vec<RelayUrl>,
    lane: CommandLane,
) -> Vec<RelayUrl> {
    if relays.is_empty() {
        return relays;
    }
    let available: Vec<RelayUrl> = relays
        .iter()
        .filter(|u| !is_recently_refused(u) && !is_lane_rate_limited(u, lane))
        .cloned()
        .collect();
    if !available.is_empty() {
        return available;
    }
    if let Some(best) = relays
        .into_iter()
        .filter(|u| !is_recently_refused(u))
        .min_by_key(|u| lane_rate_limit_remaining_ms(u, lane))
    {
        return vec![best];
    }
    Vec::new()
}

/// Filter `relays` for `REQ` fetches to omit currently refused or REQ-lane
/// rate-limited relays whenever at least one healthy relay remains.
pub fn filter_available_relays(relays: Vec<RelayUrl>) -> Vec<RelayUrl> {
    filter_available_relays_for_lane(relays, CommandLane::Req)
}

/// Default cooldown (ms) when a relay answers `rate-limited:` without a `retry-after`.
pub const DEFAULT_RATE_LIMIT_COOLDOWN_MS: u64 = 15_000;

/// Per-(relay, lane) rate-limit cooldown gate (`(relay_key, CommandLane) -> unblock_at_ms`).
/// Runtime-free so both the notification dispatcher and the publish queue can
/// update and consult it without touching Dioxus signals.
static RATE_LIMIT_UNTIL: LazyLock<Mutex<HashMap<(String, CommandLane), u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn rate_limit_map() -> std::sync::MutexGuard<'static, HashMap<(String, CommandLane), u64>> {
    RATE_LIMIT_UNTIL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Record a rate-limit cooldown for `(relay_url, lane)`.
pub fn record_lane_rate_limit(relay_url: &RelayUrl, lane: CommandLane, cooldown_ms: u64) {
    let now_ms = clock_now_ms();
    let clamped = cooldown_ms.clamp(MIN_LANE_COOLDOWN_MS, MAX_RATE_LIMIT_COOLDOWN_MS);
    let until = now_ms.saturating_add(clamped);
    let key = (relay_hint_key(relay_url.as_str()), lane);
    let mut map = rate_limit_map();
    map.retain(|_, exp| *exp > now_ms);
    map.entry(key)
        .and_modify(|exp| {
            if until > *exp {
                *exp = until;
            }
        })
        .or_insert(until);
}

/// Record a rate-limit cooldown for `relay_url` across all command lanes.
pub fn record_rate_limit(relay_url: &RelayUrl, cooldown_ms: u64) {
    let clamped = cooldown_ms.clamp(1_000, MAX_RATE_LIMIT_COOLDOWN_MS);
    for lane in CommandLane::ALL {
        record_lane_rate_limit(relay_url, lane, clamped);
    }
}

/// Remaining cooldown in milliseconds for `(relay_url, lane)` (0 if unblocked).
pub fn lane_rate_limit_remaining_ms(relay_url: &RelayUrl, lane: CommandLane) -> u64 {
    let now_ms = clock_now_ms();
    let key = (relay_hint_key(relay_url.as_str()), lane);
    rate_limit_map()
        .get(&key)
        .map(|exp| exp.saturating_sub(now_ms))
        .unwrap_or(0)
}

/// Whether `(relay_url, lane)` is currently inside a rate-limit cooldown window.
pub fn is_lane_rate_limited(relay_url: &RelayUrl, lane: CommandLane) -> bool {
    lane_rate_limit_remaining_ms(relay_url, lane) > 0
}

/// Remaining cooldown in milliseconds across any lane for `relay_url` (0 if unblocked).
pub fn rate_limit_remaining_ms(relay_url: &RelayUrl) -> u64 {
    let now_ms = clock_now_ms();
    let relay_k = relay_hint_key(relay_url.as_str());
    let map = rate_limit_map();
    CommandLane::ALL
        .into_iter()
        .filter_map(|lane| map.get(&(relay_k.clone(), lane)))
        .map(|exp| exp.saturating_sub(now_ms))
        .max()
        .unwrap_or(0)
}

/// Whether `relay_url` is currently inside a rate-limit cooldown window on any lane.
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
        clear_rate_limits();
        clear_learned_capabilities();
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

    #[test]
    fn retry_after_parsing_and_per_lane_cooldown_isolation() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        TEST_CLOCK.store(1_000_000, std::sync::atomic::Ordering::Relaxed);

        assert_eq!(
            parse_retry_after_ms("rate-limited: slow down; retry-after 2500"),
            Some(2_500)
        );
        assert_eq!(parse_retry_after_ms("retry after 750ms"), Some(750));
        assert_eq!(parse_retry_after_ms("slow down, retry-after: 5s"), Some(5_000));
        assert_eq!(parse_retry_after_ms("try again in 3 seconds"), Some(3_000));
        assert_eq!(parse_retry_after_ms("retry-after 999999999"), Some(MAX_RATE_LIMIT_COOLDOWN_MS));
        assert_eq!(parse_retry_after_ms("normal close"), None);

        let relay = url("wss://lanes.example.com/");
        let same_without_slash = url("wss://lanes.example.com");

        // Rate-limit EVENT lane only via OK feedback.
        let outcome = record_relay_feedback(
            &relay,
            CommandLane::Event,
            "rate-limited: publishing too fast; retry-after 4200",
        );
        assert_eq!(outcome.retry_after_ms, Some(4_200));
        assert!(outcome.rate_limited);
        assert!(outcome.is_adaptable_only());

        // Event lane is cooled down; Req and Count lanes remain unblocked!
        assert!(is_lane_rate_limited(&same_without_slash, CommandLane::Event));
        assert_eq!(
            lane_rate_limit_remaining_ms(&same_without_slash, CommandLane::Event),
            4_200
        );
        assert!(!is_lane_rate_limited(&relay, CommandLane::Req));
        assert!(!is_lane_rate_limited(&relay, CommandLane::Count));

        // filter_available_relays filters on Req lane, so relay stays available for REQs.
        let other = url("wss://other.example.com");
        assert_eq!(
            filter_available_relays(vec![relay.clone(), other.clone()]),
            vec![relay.clone(), other.clone()]
        );

        // Now rate-limit Count lane independently via NOTICE.
        let notice = record_notice_feedback(&relay, "count queries rate-limited; retry-after 900");
        assert_eq!(notice.retry_after_ms, Some(900));
        assert!(is_lane_rate_limited(&relay, CommandLane::Count));
        assert_eq!(lane_rate_limit_remaining_ms(&relay, CommandLane::Count), 900);
        assert!(!is_lane_rate_limited(&relay, CommandLane::Req));

        // Advance past Count cooldown (900ms) while Event cooldown (4200ms) still active.
        TEST_CLOCK.store(1_001_000, std::sync::atomic::Ordering::Relaxed);
        assert!(!is_lane_rate_limited(&relay, CommandLane::Count));
        assert!(is_lane_rate_limited(&relay, CommandLane::Event));
        assert_eq!(lane_rate_limit_remaining_ms(&relay, CommandLane::Event), 3_200);
        TEST_CLOCK.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    #[test]
    fn classifies_unprefixed_closed_refusal_frames() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        assert!(is_refusal_message("unauthorized: member access only"));
        assert!(is_structural_refusal("access denied for this pubkey"));
        assert!(is_structural_refusal("membership required"));
        assert!(is_structural_refusal("you are banned from this relay"));
        assert!(is_refusal_message("too many concurrent subscriptions"));
        assert!(is_refusal_message("server busy, try later"));
        assert!(is_refusal_message("overloaded"));
        // Normal close frames must remain non-refusals.
        assert!(!is_refusal_message("going offline"));
        assert!(!is_refusal_message("duplicate subscription sub-1"));
    }

    #[test]
    fn parses_dynamic_max_limit_and_max_filters_without_hardcoded_200() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        TEST_CLOCK.store(2_000_000, std::sync::atomic::Ordering::Relaxed);

        assert_eq!(parse_max_limit_from_message("limit too high: max 500"), Some(500));
        assert_eq!(parse_max_limit_from_message("max_limit: 75"), Some(75));
        assert_eq!(parse_max_limit_from_message("limit must be <= 128"), Some(128));
        assert_eq!(parse_max_limit_from_message("limit too high"), Some(200));
        assert_eq!(parse_max_limit_from_message("rate-limited: slow down"), None);

        assert_eq!(parse_max_filters_from_message("too many filters: max 10"), Some(10));
        assert_eq!(parse_max_filters_from_message("max_filters: 3"), Some(3));
        assert_eq!(parse_max_filters_from_message("maximum 6 filters per REQ"), Some(6));
        assert_eq!(parse_max_filters_from_message("more than 4 filters not allowed"), Some(4));
        assert_eq!(parse_max_filters_from_message("too many filters"), Some(4));

        let relay = url("wss://dynamic-limits.example.com");
        record_relay_feedback(&relay, CommandLane::Req, "error: limit too high, max 75");
        record_notice_feedback(&relay, "NOTICE: maximum 2 filters per subscription");
        assert_eq!(learned_max_limit(&relay), Some(75));
        assert_eq!(learned_max_filters(&relay), Some(2));

        // NIP-11 tighter cap overrides looser learned cap.
        record_nip11_limits(&relay, Some(50), Some(3));
        assert_eq!(learned_max_limit(&relay), Some(50));
        assert_eq!(learned_max_filters(&relay), Some(2));

        // Expires after LEARNED_HINTS_TTL_MS.
        TEST_CLOCK.store(
            2_000_000 + LEARNED_HINTS_TTL_MS + 1,
            std::sync::atomic::Ordering::Relaxed,
        );
        assert_eq!(learned_max_limit(&relay), None);
        assert_eq!(learned_max_filters(&relay), None);
        TEST_CLOCK.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    #[test]
    fn learns_disallowed_kinds_and_splits_sibling_reqs() {
        use nostr::event::Kind;

        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        TEST_CLOCK.store(3_000_000, std::sync::atomic::Ordering::Relaxed);

        assert_eq!(
            parse_disallowed_kinds_from_message("blocked: kind 1059 not allowed"),
            vec![1059]
        );
        assert_eq!(
            parse_disallowed_kinds_from_message("unsupported: kinds [4, 1059] are not supported"),
            vec![4, 1059]
        );
        assert_eq!(
            parse_disallowed_kinds_from_message("disallowed kind: 30078"),
            vec![30078]
        );
        // Must not match unrelated sentences containing "kindly" or no rejection cue.
        assert!(parse_disallowed_kinds_from_message("kindly reconnect in 5s").is_empty());
        assert!(parse_disallowed_kinds_from_message("kind 1 accepted").is_empty());

        let relay = url("wss://adaptive.example.com/");
        let fb = record_relay_feedback(
            &relay,
            CommandLane::Req,
            "blocked: kind 1059 not allowed; max_filters: 2; max_limit: 50",
        );
        assert!(fb.is_adaptable_only());
        assert_eq!(fb.disallowed_kinds, vec![1059]);
        assert!(learned_disallowed_kinds(&relay).contains(&1059));

        let filters = vec![
            // Mixed kinds: 1059 stripped, kind 1 kept, limit 300 clamped to 50.
            Filter::new()
                .kinds([Kind::TextNote, Kind::GiftWrap])
                .limit(300),
            // Only disallowed kind: dropped completely.
            Filter::new().kind(Kind::GiftWrap).limit(20),
            // Allowed kind under limit: kept intact.
            Filter::new().kind(Kind::Reaction).limit(25),
            // Wildcard filter (no explicit kinds): preserved safely, limit clamped to 50.
            Filter::new().limit(120),
        ];

        // Trailing-slash-agnostic lookup splits 3 surviving filters into [2, 1] sibling REQs.
        let batches = split_filters_for_relay("wss://adaptive.example.com", filters);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].len(), 2);
        assert_eq!(batches[1].len(), 1);

        // First filter had kind 1059 stripped and limit clamped to 50.
        let f0 = &batches[0][0];
        assert_eq!(
            f0.kinds.as_ref().map(|ks| ks.iter().map(|k| k.as_u16()).collect::<Vec<_>>()),
            Some(vec![1])
        );
        assert_eq!(f0.limit, Some(50));

        // Second surviving filter is Reaction with limit 25.
        assert_eq!(batches[0][1].limit, Some(25));
        assert_eq!(
            batches[0][1]
                .kinds
                .as_ref()
                .map(|ks| ks.iter().map(|k| k.as_u16()).collect::<Vec<_>>()),
            Some(vec![7])
        );

        // Third surviving filter (in second sibling REQ) is wildcard with limit clamped to 50.
        assert!(batches[1][0].kinds.is_none());
        assert_eq!(batches[1][0].limit, Some(50));

        // Disallowed kinds expire after TTL.
        TEST_CLOCK.store(
            3_000_000 + LEARNED_HINTS_TTL_MS + 1,
            std::sync::atomic::Ordering::Relaxed,
        );
        assert!(learned_disallowed_kinds(&relay).is_empty());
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
