//! Room-scoped relay computation.
//!
//! A nest room's effective relay set is the union of:
//!   1. The local user's NIP-65 read relays (durable baseline)
//!   2. The naddr's relay hints (where the room event was found)
//!   3. The room event's `relays` tag (where the host publishes updates)
//!
//! Room-relay scoping for live activities: subscriptions and fetches for
//! room presence (10312),
//! room updates (30312), admin commands (4312), and chat (1311) target
//! this set so edits and stage promotions on a room-specific relay are
//! received without manual relay addition.
//!
//! All URLs are normalized to strings; invalid URLs and non-wss schemes
//! are dropped so a malformed hint can't widen the subscription to an
//! insecure transport.
//!
//! # Subscription-target relays
//!
//! Room relays are one instance of a general shape: a relay the app adds to
//! the pool only to REQ from it (room relays, relay-feed relays, ephemeral
//! profile relays, marketplace relays) is never a relay the user publishes
//! to. Such relays are added with the `GOSSIP` capability and nothing else:
//!
//! * targeted calls reach them (`can_read()` includes `GOSSIP`; targeted
//!   subscribe/fetch bypass capability checks for pool members), while
//!   default `client.relays()` snapshots (a `READ | WRITE` filter) and the
//!   auto-fanout REQs built from them never include them;
//! * a component that adds one tracks **only the URLs it actually inserted**
//!   (`add_relay` returns `Ok(true)` only for a new insertion — `Ok(false)`
//!   means a pre-existing member or an admission-policy rejection) and
//!   force-removes exactly those on cleanup, so the user's own relays are
//!   never collaterally removed;
//! * a GOSSIP-only member nobody owns any more is evictable by
//!   `coverage::cleanup_gossip_relays`. Relays an active view still depends
//!   on must be exempt from that sweep: the nest room registers in
//!   [`active_room_relay_urls`], every other view (a group page) with
//!   [`retain_view_relays`]; the sweep consumes their union,
//!   [`active_view_relay_urls`], alongside `EPHEMERAL_IN_USE`.
//!
//! Pure pieces of that contract live here: [`diff_pool_membership]] (which
//! URLs a caller must add), [`is_gossip_only`]/[`is_ephemeral_subscription_relay`]
//! (capability predicates) and [`normalize_relay_url_set`] (registry URL form).

use super::signals::{RelayPoolStoreStoreExt, RelaySource, RELAY_POOL};
use dioxus::prelude::ReadableExt;
use futures::StreamExt;
use nostr_sdk::relay::RelayCapabilities;
use nostr::types::url::RelayUrl;
use std::collections::HashSet;
use std::time::Duration;

/// Relays added to the pool for the duration of a nest room view.
/// Returned by [`ensure_room_relays`]; pass `newly_added` back to
/// [`cleanup_room_relays`] when the room viewer unmounts.
#[derive(Clone, Debug, Default)]
pub struct RoomRelayMembership {
    /// Only the URLs we added to the pool — use for cleanup.
    pub newly_added: Vec<String>,
}

/// Ensure a nest room's relay URLs (naddr hints + the 30312 `relays` tag)
/// are pool members so targeted subscriptions (`subscribe_to`) can reach
/// them.
///
/// The SDK's `subscribe_targeted` hard-fails the ENTIRE call with
/// `RelayNotFound` when any URL is not a pool member — and room hosts
/// publish `relays` tags pointing at their own outbox, which our
/// pool doesn't contain. This adds the missing relays with GOSSIP-only
/// flags: reachable by targeted calls (`can_read()` includes GOSSIP) but
/// invisible to generic broadcast snapshots (same rationale as
/// `coverage::connect_ephemeral_relays`), and DURABLE for the room view —
/// `reconnect(true)` with no idle timeout so quiet rooms don't lose their
/// relay mid-session.
pub async fn ensure_room_relays(client: &nostr_sdk::client::Client, urls: &[String]) -> RoomRelayMembership {
    // Diff against the FULL pool membership (`.all()`) — GOSSIP-only
    // members are excluded from default `client.relays()` snapshots.
    let members: std::collections::HashSet<String> = client
        .relays()
        .all()
        .await
        .keys()
        .map(|u| crate::utils::relay::normalize_known_relay_url(u.as_str()))
        .collect();

    let mut seen = std::collections::HashSet::new();
    let mut to_add: Vec<nostr::types::url::Url> = Vec::new();
    for url in urls {
        if !is_valid_wss_url(url) {
            continue;
        }
        let normalized = crate::utils::relay::normalize_known_relay_url(url);
        if !seen.insert(normalized.clone()) || members.contains(&normalized) {
            continue;
        }
        let upgraded = crate::utils::relay::upgrade_to_secure_relay_url(&normalized);
        // `upgrade_to_secure_relay_url` handles ws→wss, but `wss://*.onion`
        // still can't dial without a SOCKS proxy — keep it out of the pool
        // (uniform with the coverage funnel rule).
        if !crate::stores::relay::coverage::is_connectable_relay_url(&upgraded) {
            log::warn!(
                "Skipping unconnectable room relay (room_relays): {}",
                upgraded
            );
            continue;
        }
        if let Ok(parsed) = nostr::types::url::Url::parse(&upgraded) {
            to_add.push(parsed);
        }
    }
    if to_add.is_empty() {
        return RoomRelayMembership::default();
    }

    // Track only the URLs THIS call inserted: `add_relay` returns `Ok(true)`
    // only for a new insertion. `Ok(false)` means another task won the race
    // for the URL (that owner tracks it) or the admission policy rejected it
    // (it is not in the pool) — either way it is not ours to force-remove on
    // unmount, so it must stay out of `newly_added` (and therefore out of
    // the active-room registry the gossip sweep consults).
    let mut newly_added: Vec<String> = Vec::with_capacity(to_add.len());
    for url in &to_add {
        match client
            .add_relay(url.as_str())
            .capabilities(RelayCapabilities::GOSSIP)
            .reconnect(true)
            .await
        {
            Ok(true) => newly_added.push(url.to_string()),
            Ok(false) => log::debug!(
                "Room relay {} already in pool or rejected; not tracked for cleanup",
                url
            ),
            Err(e) => log::warn!("Could not add room relay {}: {}", url, e),
        }
    }

    // Connect with bounded concurrency (mirrors connect_ephemeral_relays).
    // Unlike the ephemeral variant, relays that fail to connect STAY in the
    // pool: `reconnect(true)` lets the SDK retry, and a dormant member is
    // harmless (relay-level failures land in `Output::failed`, not fatal).
    let connected: Vec<String> = futures::stream::iter(to_add.clone())
        .map(|url| {
            let client = client.clone();
            async move {
                if client
                    .try_connect_relay(url.as_str(), Duration::from_secs(3))
                    .await
                    .is_ok()
                {
                    Some(url.to_string())
                } else {
                    None
                }
            }
        })
        .buffer_unordered(5)
        .filter_map(|r| async { r })
        .collect()
        .await;
    log::info!(
        "Room-scoped relays: {} added to pool, {}/{} connected",
        newly_added.len(),
        connected.len(),
        to_add.len()
    );

    // Canonical Url form (trailing "/" on bare hosts) so cleanup's
    // force_remove matches the pool keys — same convention as
    // connect_ephemeral_relays.
    RoomRelayMembership { newly_added }
}

/// Remove room-scoped relays added by [`ensure_room_relays`] when the room
/// viewer unmounts. Only force-removes relays that are still GOSSIP-only
/// ([`is_gossip_only`]) — if the user adopted one as their own mid-session
/// (READ/WRITE flags), it is left alone.
pub async fn cleanup_room_relays(client: &nostr_sdk::client::Client, urls: &[String]) {
    let all = client.relays().all().await;
    let gossip_only: HashSet<RelayUrl> = all
        .iter()
        .filter(|(_, relay)| is_gossip_only(&relay.capabilities().load()))
        .map(|(url, _)| url.clone())
        .collect();
    for url in urls {
        if let Ok(parsed) = RelayUrl::parse(url)
            && gossip_only.contains(&parsed) {
                let _ = client.remove_relay(parsed).force().await;
            }
    }
}

/// Pure capability predicate: `GOSSIP` and nothing else.
///
/// The shape [`ensure_room_relays`] (and every other subscription-target
/// add) creates, and the shape `coverage::cleanup_gossip_relays` evicts. A
/// relay that still carries READ, WRITE or DISCOVERY belongs to the user or
/// to a directory service and is never swept.
pub fn is_gossip_only(caps: &RelayCapabilities) -> bool {
    caps.has_all(RelayCapabilities::GOSSIP)
        && !caps.has_any(
            RelayCapabilities::READ | RelayCapabilities::WRITE | RelayCapabilities::DISCOVERY,
        )
}

/// Pure predicate for the profile-viewer reset: is this pool member an
/// ephemeral relay (`coverage::connect_ephemeral_relays` shape) that is
/// still in use?
///
/// `in_use` is the `EPHEMERAL_IN_USE` claim and is the discriminator: a
/// GOSSIP-only member nobody has claimed belongs to another owner (feed,
/// room, outbox routing) and is left alone. The capability part checks the
/// shape those relays are actually created with — `GOSSIP` without
/// `DISCOVERY` — so directory/indexer members are never force-removed by a
/// profile change even if a stale claim pointed at one.
#[cfg(test)]
pub fn is_ephemeral_subscription_relay(caps: &RelayCapabilities, in_use: bool) -> bool {
    in_use && caps.has_all(RelayCapabilities::GOSSIP) && !caps.has_all(RelayCapabilities::DISCOVERY)
}

/// Registry of the relay URLs the active nest room added to the pool — the
/// set `coverage::cleanup_gossip_relays` must skip while the room view is
/// mounted, so the sweep never yanks a GOSSIP-only relay a live room
/// subscription (presence, room updates, admin, chat) still targets.
///
/// Sourced read-only from `NEST_ROOM.pool_added_relays`, which the nest
/// viewer records from [`ensure_room_relays`] and clears on unmount; a
/// room switch or unmount therefore shrinks the registry before its relays
/// become sweepable. Empty when no room is open.
///
/// URLs are in canonical `Url::to_string()` form; normalize the pool key
/// with `crate::utils::relay::normalize_known_relay_url` (the
/// `EPHEMERAL_IN_USE` convention) before testing membership. Must be called
/// on the Dioxus runtime thread (it reads a global store) — the health-poll
/// sweep already is. A transient borrow conflict reads as an empty registry
/// (logged) rather than panicking inside the health-poll loop, which would
/// end polling for the session.
// Consumed by `coverage::cleanup_gossip_relays` (R5 sweep exemption); drop
// this allow once that call site lands.
pub fn active_room_relay_urls() -> HashSet<String> {
    #[cfg(feature = "nests")]
    {
        let registry = &crate::stores::social::nest_room_store::NEST_ROOM;
        let tracked: Vec<String> = match registry.try_peek() {
            Ok(state) => state.pool_added_relays.clone(),
            Err(e) => {
                log::warn!(
                    "Active-room relay registry unreadable ({}); sweep sees no room relays",
                    e
                );
                Vec::new()
            }
        };
        normalize_relay_url_set(&tracked)
    }
    #[cfg(not(feature = "nests"))]
    {
        HashSet::new()
    }
}

/// Relays an active view outside the nest room added through
/// [`ensure_room_relays`] and still depends on — a group page holds its
/// relay this way. The nest room tracks its own in `NEST_ROOM`
/// ([`active_room_relay_urls`]); every other view registers here. Both exist
/// for one reason: `coverage::cleanup_gossip_relays` must not sweep a
/// GOSSIP-only relay a live subscription still targets.
static VIEW_RELAYS_IN_USE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, usize>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Exempt `urls` from the dormant-relay sweep until the matching
/// [`release_view_relays`]. Reference-counted so two concurrent views sharing
/// a relay do not clear each other's protection when one unmounts.
pub fn retain_view_relays(urls: &[String]) {
    let mut held = VIEW_RELAYS_IN_USE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for url in normalize_relay_url_set(urls) {
        *held.entry(url).or_insert(0) += 1;
    }
}

/// Drop one exemption taken by [`retain_view_relays`]. Removes the relay only
/// when its last retaining view releases it.
pub fn release_view_relays(urls: &[String]) {
    let mut held = VIEW_RELAYS_IN_USE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for url in normalize_relay_url_set(urls) {
        if let Some(count) = held.get_mut(&url) {
            if *count <= 1 {
                held.remove(&url);
            } else {
                *count -= 1;
            }
        }
    }
}

/// Every relay an active view still depends on: the nest room's and those
/// registered with [`retain_view_relays`]. The set
/// `coverage::cleanup_gossip_relays` consults.
pub fn active_view_relay_urls() -> HashSet<String> {
    let mut set = active_room_relay_urls();
    let held = VIEW_RELAYS_IN_USE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    set.extend(held.keys().cloned());
    set
}

/// Pure core of [`active_room_relay_urls`]: canonicalize and deduplicate a
/// list of tracked relay URLs, dropping blanks. Unparseable entries pass
/// through unchanged so a malformed entry still matches an identically
/// malformed pool key.
pub fn normalize_relay_url_set(urls: &[String]) -> HashSet<String> {
    urls.iter()
        .filter(|url| !url.trim().is_empty())
        .map(|url| crate::utils::relay::normalize_known_relay_url(url))
        .collect()
}

/// Result of [`diff_pool_membership`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PoolMembershipDiff {
    /// Every parseable URL as a `RelayUrl`, deduplicated (the trailing slash
    /// is irrelevant — `RelayUrl` compares the parsed URL), input order
    /// preserved. Use as the targeted subscription/fetch targets.
    pub targets: Vec<RelayUrl>,
    /// The subset of `targets` absent from `members` — the candidates for
    /// `add_relay`. Only URLs whose `add_relay` then returns `Ok(true)` are
    /// really new, and only those are tracked for cleanup.
    pub to_add: Vec<RelayUrl>,
}

/// Decide which of `urls` are already pool members and which a caller has to
/// add — the pure counterpart of a subscription-target add loop.
///
/// `members` must be the FULL pool (`client.relays().all()`), not the default
/// `client.relays()` snapshot: the default filters to READ|WRITE members and
/// hides GOSSIP-only and DISCOVERY-only ones, which turns every feed switch
/// into a redundant `add_relay` that stamps GOSSIP onto a relay that is not
/// ours (an indexer, another view's target).
pub fn diff_pool_membership(urls: &[String], members: &HashSet<RelayUrl>) -> PoolMembershipDiff {
    let mut seen: HashSet<RelayUrl> = HashSet::with_capacity(urls.len());
    let mut diff = PoolMembershipDiff::default();
    for raw in urls {
        let Ok(parsed) = RelayUrl::parse(raw) else {
            continue;
        };
        if !seen.insert(parsed.clone()) {
            continue;
        }
        if !members.contains(&parsed) {
            diff.to_add.push(parsed.clone());
        }
        diff.targets.push(parsed);
    }
    diff
}

/// Compute the effective relay set for a room from its component sources.
///
/// Pure function over the three input slices — callers pass `user_relays`
/// sourced reactively from `RELAY_POOL` (see [`user_nip65_relays`]) so the
/// result tracks changes to the user's relay list.
#[cfg_attr(not(feature = "nests"), allow(dead_code))]
pub fn effective_room_relays(
    user_relays: &[String],
    naddr_hints: &[String],
    room_relays: &[String],
) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for url in user_relays.iter().chain(naddr_hints).chain(room_relays) {
        if !is_valid_wss_url(url) {
            continue;
        }
        let normalized = url.trim_end_matches('/').to_string();
        if seen.insert(normalized.clone()) {
            out.push(normalized);
        }
    }
    out
}

/// Snapshot of the user's own NIP-65 read relays from the global pool signal.
///
/// Reads `RELAY_POOL` and filters to entries whose `source` is `UserNip65`
/// and whose `has_read` flag is set. Disconnected relays are kept — the
/// subscription layer will skip them if it can't connect, but the user
/// explicitly listed them so we honor the intent.
#[cfg_attr(not(feature = "nests"), allow(dead_code))]
pub fn user_nip65_relays() -> Vec<String> {
    let pool = RELAY_POOL.resolve();
    pool.data()
        .read()
        .iter()
        .filter(|r| r.source == RelaySource::UserNip65 && r.has_read)
        .map(|r| r.url.trim_end_matches('/').to_string())
        .collect()
}

/// Validate that `url` is a `wss://` (or localhost `ws://`) URL.
///
/// `ws://` is permitted only on localhost for dev relays; production nests
/// relays are always TLS. Bare URLs without a scheme are rejected.
fn is_valid_wss_url(url: &str) -> bool {
    if url.starts_with("wss://") {
        return true;
    }
    if url.starts_with("ws://") {
        let host_part = url.trim_start_matches("ws://");
        let host = host_part.split([':', '/']).next().unwrap_or("");
        return host == "localhost" || host == "127.0.0.1";
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dedup_and_trim_trailing_slash() {
        let result = effective_room_relays(
            &["wss://a.com".into(), "wss://b.com/".into()],
            &["wss://b.com".into()],
            &["wss://c.com".into()],
        );
        assert_eq!(result, vec!["wss://a.com", "wss://b.com", "wss://c.com"]);
    }

    #[test]
    fn test_rejects_non_wss() {
        let result = effective_room_relays(
            &["https://a.com".into(), "wss://b.com".into()],
            &[],
            &[],
        );
        assert_eq!(result, vec!["wss://b.com"]);
    }

    #[test]
    fn test_allows_localhost_ws() {
        let result = effective_room_relays(
            &["ws://localhost:8080".into(), "ws://127.0.0.1:8080".into()],
            &[],
            &[],
        );
        assert_eq!(result.len(), 2);
    }

    #[test]
    fn test_rejects_remote_ws() {
        let result = effective_room_relays(&["ws://example.com".into()], &[], &[]);
        assert!(result.is_empty());
    }

    #[test]
    fn test_preserves_order_user_then_hints_then_room() {
        let result = effective_room_relays(
            &["wss://user.com".into()],
            &["wss://hint.com".into()],
            &["wss://room.com".into()],
        );
        assert_eq!(
            result,
            vec!["wss://user.com", "wss://hint.com", "wss://room.com"]
        );
    }

    fn relay_url(s: &str) -> RelayUrl {
        RelayUrl::parse(s).expect("valid relay url")
    }

    fn members(urls: &[&str]) -> HashSet<RelayUrl> {
        urls.iter().map(|u| relay_url(u)).collect()
    }

    #[test]
    fn test_diff_only_non_members_are_added() {
        // `wss://b.com` is already a pool member (whatever its capabilities
        // — the caller passes the FULL pool), so only `a` must be added.
        let diff = diff_pool_membership(
            &["wss://a.com".into(), "wss://b.com".into()],
            &members(&["wss://b.com"]),
        );
        assert_eq!(diff.to_add, vec![relay_url("wss://a.com")]);
        assert_eq!(
            diff.targets,
            vec![relay_url("wss://a.com"), relay_url("wss://b.com")]
        );
    }

    #[test]
    fn test_diff_trailing_slash_is_not_a_new_relay() {
        // Pool key was inserted in canonical Url form ("wss://b.com/"); the
        // feed lists the same relay without the slash. `RelayUrl` equality
        // is by parsed URL, so this must NOT be scheduled for `add_relay`
        // (which would otherwise stamp GOSSIP onto a relay we don't own).
        let diff = diff_pool_membership(&["wss://b.com".into()], &members(&["wss://b.com/"]));
        assert!(diff.to_add.is_empty());
        assert_eq!(diff.targets, vec![relay_url("wss://b.com/")]);
    }

    #[test]
    fn test_diff_dedups_and_skips_unparseable() {
        let diff = diff_pool_membership(
            &[
                "wss://a.com".into(),
                "wss://a.com/".into(),
                "https://x.com".into(),
                "relay.example.com".into(),
                String::new(),
            ],
            &HashSet::new(),
        );
        assert_eq!(diff.targets, vec![relay_url("wss://a.com")]);
        assert_eq!(diff.to_add, diff.targets);
    }

    #[test]
    fn test_diff_preserves_input_order() {
        let diff = diff_pool_membership(
            &[
                "wss://c.com".into(),
                "wss://a.com".into(),
                "wss://b.com".into(),
            ],
            &members(&["wss://b.com"]),
        );
        assert_eq!(
            diff.to_add,
            vec![relay_url("wss://c.com"), relay_url("wss://a.com")]
        );
        assert_eq!(
            diff.targets,
            vec![
                relay_url("wss://c.com"),
                relay_url("wss://a.com"),
                relay_url("wss://b.com")
            ]
        );
    }

    #[test]
    fn test_diff_empty_inputs() {
        assert_eq!(
            diff_pool_membership(&[], &HashSet::new()),
            PoolMembershipDiff::default()
        );
    }

    #[test]
    fn test_gossip_only_predicate() {
        assert!(is_gossip_only(&RelayCapabilities::GOSSIP));
        // User relay / default add_relay shape.
        assert!(!is_gossip_only(&RelayCapabilities::default()));
        assert!(!is_gossip_only(&RelayCapabilities::READ));
        assert!(!is_gossip_only(&RelayCapabilities::WRITE));
        // Directory/indexer shape.
        assert!(!is_gossip_only(&RelayCapabilities::DISCOVERY));
        assert!(!is_gossip_only(&RelayCapabilities::NONE));
        // Adopted by the user mid-session, or a discovery relay that
        // received a stray GOSSIP flag.
        assert!(!is_gossip_only(
            &(RelayCapabilities::GOSSIP | RelayCapabilities::READ)
        ));
        assert!(!is_gossip_only(
            &(RelayCapabilities::GOSSIP | RelayCapabilities::WRITE)
        ));
        assert!(!is_gossip_only(
            &(RelayCapabilities::GOSSIP | RelayCapabilities::DISCOVERY)
        ));
    }

    #[test]
    fn test_ephemeral_subscription_relay_predicate() {
        // The shape `connect_ephemeral_relays` creates, still claimed.
        assert!(is_ephemeral_subscription_relay(
            &RelayCapabilities::GOSSIP,
            true
        ));
        // Same shape, claim released: owned by somebody else now.
        assert!(!is_ephemeral_subscription_relay(
            &RelayCapabilities::GOSSIP,
            false
        ));
        // Directory/indexer members are never ephemeral targets, claimed or not.
        assert!(!is_ephemeral_subscription_relay(
            &RelayCapabilities::DISCOVERY,
            true
        ));
        assert!(!is_ephemeral_subscription_relay(
            &(RelayCapabilities::GOSSIP | RelayCapabilities::DISCOVERY),
            true
        ));
        // No GOSSIP flag: a user relay or a capability-less member, even if a
        // stale claim pointed at it.
        assert!(!is_ephemeral_subscription_relay(
            &RelayCapabilities::default(),
            true
        ));
        assert!(!is_ephemeral_subscription_relay(
            &RelayCapabilities::NONE,
            true
        ));
    }

    #[test]
    fn test_normalize_relay_url_set() {
        let set = normalize_relay_url_set(&[
            "wss://a.com".into(),
            "wss://a.com/".into(),
            "   ".into(),
            "wss://b.com/".into(),
        ]);
        assert_eq!(
            set,
            HashSet::from(["wss://a.com/".to_string(), "wss://b.com/".to_string()])
        );
    }

    #[test]
    fn test_normalize_relay_url_set_keeps_unparseable_verbatim() {
        let set = normalize_relay_url_set(&["not a url".into()]);
        assert_eq!(set, HashSet::from(["not a url".to_string()]));
    }

    #[test]
    fn test_view_relay_exemption_is_held_until_released() {
        // The nest-room half of the union reads a global store, which needs a
        // Dioxus runtime and a current scope. The dom must outlive the guard:
        // it owns the runtime.
        use dioxus::prelude::*;
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus_core::ScopeId::ROOT, || {
            // URLs no other test uses; released again at the end so the
            // shared registry is left as it was found.
            let urls = vec!["wss://view-exemption.example".to_string()];
            let canonical = HashSet::from(["wss://view-exemption.example/".to_string()]);
            assert!(active_view_relay_urls().is_disjoint(&canonical));

            // Spelled without the trailing slash on purpose: the registry
            // normalizes, so it must still match the canonical pool-key form.
            retain_view_relays(&urls);
            assert!(active_view_relay_urls().is_superset(&canonical));

            release_view_relays(&urls);
            assert!(active_view_relay_urls().is_disjoint(&canonical));
        });
    }
}
