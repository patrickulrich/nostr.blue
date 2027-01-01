//! Specialty relay management
//!
//! Provides unified handling for specialty relays (video, GIF, DVM, etc.)
//! using nostr-sdk's built-in relay management APIs.
//!
//! # Design
//!
//! Specialty relays are relays that host specific content types (video, GIFs, etc.)
//! and need to be added to the pool temporarily or for the session. This module
//! provides consistent patterns for:
//!
//! - Adding relays temporarily and tracking which were newly added
//! - Ensuring relays are connected before querying
//! - Cleaning up temporary relays after use
use nostr_sdk::prelude::*;
use std::time::Duration;
/// Well-known specialty relay URLs
pub mod urls {
    pub const VIDEO: &str = "wss://relay.divine.video";
    pub const GIF: &str = "wss://relay.gifbuddy.lol";
    /// Dedicated internet radio catalog relay (kind 31237, WaveFunc lists 30078,
    /// observer rankings/health 31238–31240). Strict kind/tag allowlist & 24-sub
    /// limit: MUST stay GOSSIP-only so unrelated app REQs never trigger refusal bans.
    pub const RADIO: &str = "wss://relay.wavefunc.live";
    /// Basspistol collective music aggregator — primary host of kind-36787
    /// (Nostr music track) events.
    pub const MUSIC_BASSPISTOL: &str = "wss://drops.basspistol.org";
    /// nostria's music relay — additional kind-36787 breadth.
    pub const MUSIC_NOSTRIA: &str = "wss://ribo.nostria.app";
    /// Livelier bridge — Owncast → Nostr NIP-53 live streams (kind 30311);
    /// chat (kind 1311) flows through the events' `relays` tag.
    pub const LIVELIER: &str = "wss://livestream.livelier.live";
    /// Dedicated Attestations & Trusted Lists relay (kinds 31871–31874, 11871, 30392–30395).
    /// Strict kind-allowlist write policy & 20-sub limit: MUST stay GOSSIP-only.
    pub const ATTESTATION: &str = "wss://relay.attestr.xyz";
    /// Community calendar & geo-tagged NIP-52 event relay (kinds 31922–31925).
    /// Added with `GOSSIP`-only capability so untargeted READ/WRITE broadcasts
    /// never pollute home/notification feeds.
    pub const EVENTS_COMMUNITY: &str = "wss://relay.satlantis.io";
    /// Public NIP-52 calendar & scheduling relay preset (GOSSIP-only).
    pub const EVENTS_CALENDAR: &str = "wss://relay.nostrcal.com";
    /// Public NIP-34 git discovery relays (`GOSSIP`-only so untargeted social
    /// REQs and public broadcasts never pollute code relays).
    #[cfg_attr(not(feature = "code_hosting"), allow(dead_code))]
    pub const CODE_DISCOVERY: &[&str] = &[
        "wss://relay.ngit.dev",
        "wss://git.shakespeare.diy",
        "wss://git.nostrhub.io",
        "wss://gitnostr.com",
    ];
    /// Primary NKBIP & knowledge-base discovery relays (kinds 30040, 30041,
    /// 30045, 30817, 30818). MUST stay `GOSSIP`-only so general social
    /// READ/WRITE traffic never leaks onto specialty knowledge relays.
    pub const KNOWLEDGE_BASE: &[&str] = &[
        "wss://thecitadel.nostr1.com",
        "wss://theforest.nostr1.com",
    ];
    /// Public NIP-54 wiki discovery relays (`GOSSIP`-only).
    pub const WIKI_DISCOVERY: &[&str] = &[
        "wss://relay.wikifreedia.xyz",
        "wss://thecitadel.nostr1.com",
        "wss://nostr.wine",
    ];
    /// Public NIP-53 Nests discovery fallback relays (`GOSSIP`-only).
    #[cfg_attr(not(feature = "nests"), allow(dead_code))]
    pub const NESTS_DISCOVERY: &[&str] = &[
        "wss://relay.snort.social",
        "wss://nos.lol",
        "wss://relay.damus.io",
        "wss://relay.primal.net",
    ];
    /// Gamestr gaming directory & high-score specialty relay (`GOSSIP`-only so
    /// unrelated home/notification REQs never hit it).
    pub const GAMES_GAMESTR: &str = "wss://relay.gamestr.io";
    /// Secondary score mirror relays for Gamestr `kind 30762` & `kind 5555` scores (`GOSSIP`-only).
    pub const GAMES_SCORE_MIRRORS: &[&str] = &[
        "wss://relay.ditto.pub",
        "wss://nos.lol",
        "wss://relay.damus.io",
        "wss://relay.primal.net",
    ];
    /// Public NIP-51 starter pack discovery fallback relays (`GOSSIP`-only so
    /// untargeted READ/WRITE broadcasts never leak onto public relays when a
    /// user runs private NIP-65 relays).
    pub const PACKS_DISCOVERY: &[&str] = &[
        "wss://relay.damus.io",
        "wss://nos.lol",
        "wss://relay.primal.net",
        "wss://relay.ditto.pub",
    ];
}
/// Returns `true` when E2E override mode is active and `relay_url` is NOT the
/// active local E2E relay. Keeps E2E runs 100% isolated from external relays.
fn is_blocked_by_e2e(relay_url: &str) -> bool {
    crate::stores::relay::e2e_override::active_e2e_relay().is_some()
        && !crate::stores::relay::e2e_override::is_active_e2e_relay_url(relay_url)
}

/// Add a specialty relay using granular `AddRelay` options (preserving the
/// client's native SOCKS5/Tor proxy configuration).
async fn add_specialty_relay(
    client: &Client,
    url: RelayUrl,
    caps: Option<RelayCapabilities>,
) -> Result<bool, nostr_sdk::error::Error> {
    if is_blocked_by_e2e(url.as_str()) {
        log::debug!("E2E mode: skipping external specialty relay {}", url);
        return Ok(false);
    }
    let max_latency = if crate::stores::nostr_client::is_native_proxy_configured() {
        None
    } else {
        Some(Duration::from_secs(5))
    };
    let builder = client
        .add_relay(url)
        .max_avg_latency(max_latency)
        .verify_subscriptions(true)
        .ban_relay_on_mismatch(false)
        .adjust_retry_interval(true)
        .reconnect(true);
    // Specialty relays MUST NOT carry WRITE capability by default (otherwise
    // untargeted user broadcasts leak onto video/GIF/radio specialty relays).
    let effective_caps =
        caps.unwrap_or(RelayCapabilities::READ | RelayCapabilities::GOSSIP);
    builder.capabilities(effective_caps).await
}

/// Add a NIP-50 search relay using `RelayCapabilities::GOSSIP` only so search
/// relays never pollute untargeted home-feed/notification `READ` fan-outs.
///
/// Disables strict SDK subscription verification (`verify_subscriptions(false)`)
/// because Web-of-Trust search relays (e.g. `wss://search.brainstorm.world/`)
/// may return context-expanded events exceeding `Filter::limit`, which would
/// otherwise fail the SDK's `received_events > limit` check before `match_event`.
/// Full Schnorr signature checks, NIP-40 expiry, and `NostrBlueAdmissionPolicy`
/// size/tag caps still run unconditionally, and structural filter matching +
/// `limit` enforcement run in `content_search` / `profile_search`.
async fn add_search_relay(
    client: &Client,
    url: RelayUrl,
) -> Result<bool, nostr_sdk::error::Error> {
    if is_blocked_by_e2e(url.as_str()) {
        log::debug!("E2E mode: skipping external search relay {}", url);
        return Ok(false);
    }
    let max_latency = if crate::stores::nostr_client::is_native_proxy_configured() {
        None
    } else {
        Some(Duration::from_secs(5))
    };
    client
        .add_relay(url)
        .capabilities(RelayCapabilities::GOSSIP)
        .max_avg_latency(max_latency)
        .verify_subscriptions(false)
        .ban_relay_on_mismatch(false)
        .adjust_retry_interval(true)
        .reconnect(true)
        .await
}

/// Ensure a single search relay is added (with `GOSSIP` cap and relaxed
/// `verify_subscriptions`) and connected. If the relay is already in the pool
/// (e.g. also in the user's NIP-65 READ list), its existing capabilities are
/// preserved untouched.
async fn ensure_search_relay_connected(client: &Client, relay_url: &str) -> bool {
    if is_blocked_by_e2e(relay_url) {
        log::debug!("E2E mode: skipping external search relay {}", relay_url);
        return false;
    }
    let Ok(url) = RelayUrl::parse(relay_url) else {
        log::warn!("Invalid search relay URL: {}", relay_url);
        return false;
    };
    let relays = client.relays().all().await;
    match relays.get(&url) {
        Some(relay) => {
            if relay.status() == RelayStatus::Connected {
                return true;
            }
        }
        None => match add_search_relay(client, url.clone()).await {
            Ok(true) => log::info!("Added GOSSIP-only search relay: {}", relay_url),
            Ok(false) => log::debug!("Search relay already existed: {}", relay_url),
            Err(e) => {
                log::warn!("Failed to add search relay {}: {}", relay_url, e);
                return false;
            }
        },
    }
    if let Err(e) = client.connect_relay(url.clone()).await {
        log::warn!("Failed to connect to search relay {}: {}", relay_url, e);
        return false;
    }
    let relays = client.relays().all().await;
    if let Some(relay) = relays.get(&url) {
        relay.wait_for_connection(Duration::from_secs(30)).await;
        if relay.status() == RelayStatus::Connected {
            log::info!("Search relay connected: {}", relay_url);
            return true;
        }
    }
    log::warn!("Search relay connection timeout: {}", relay_url);
    false
}

/// Add a P2P daemon relay using granular `AddRelay` options (preserving proxy
/// and disabling idle sleep so persistent GiftWrap subscriptions stay live).
/// Uses `GOSSIP` capability so public READ/WRITE broadcasts never touch P2P relays.
#[cfg_attr(not(feature = "mostro"), allow(dead_code))]
async fn add_p2p_relay(
    client: &Client,
    url: RelayUrl,
) -> Result<bool, nostr_sdk::error::Error> {
    if is_blocked_by_e2e(url.as_str()) {
        log::debug!("E2E mode: skipping external P2P relay {}", url);
        return Ok(false);
    }
    let max_latency = if crate::stores::nostr_client::is_native_proxy_configured() {
        None
    } else {
        Some(Duration::from_secs(5))
    };
    client
        .add_relay(url)
        .capabilities(RelayCapabilities::GOSSIP)
        .max_avg_latency(max_latency)
        .verify_subscriptions(true)
        .ban_relay_on_mismatch(false)
        .adjust_retry_interval(true)
        .reconnect(true)
        .sleep_when_idle(SleepWhenIdle::Disabled)
        .await
}
/// Ensure a specialty relay is connected (session-persistent).
/// Adds the relay if not present and waits for connection.
pub async fn ensure_connected(client: &Client, relay_url: &str) -> bool {
    ensure_connected_with_capabilities(client, relay_url, None).await
}

/// Ensure a relay is connected, optionally using restricted capabilities when
/// newly added (e.g. `RelayCapabilities::GOSSIP` for NIP-17 DM inbox relays so
/// public broadcast REQs/writes never touch them).
pub async fn ensure_connected_with_capabilities(
    client: &Client,
    relay_url: &str,
    caps: Option<RelayCapabilities>,
) -> bool {
    ensure_connected_with_capabilities_bounded(
        client,
        relay_url,
        caps,
        Duration::from_secs(30),
    )
    .await
}

/// Maximum number of caller-supplied `extra_urls` accepted by
/// [`ensure_gossip_relays_connected_bounded`] to prevent unbounded pool growth
/// and outbound connection fan-out from untrusted hints.
pub const MAX_SPECIALTY_EXTRA_URLS: usize = 6;

/// Validate that a specialty/gossip relay URL is safe to dial:
/// - Allows the active E2E local test relay (`is_active_e2e_relay_url`).
/// - Rejects loopback, RFC1918, link-local, cloud metadata, IPv4-mapped private IPv6,
///   and embedded credentials (`is_connectable_public_relay_url` / `is_public_relay_url`).
/// - Requires `wss://` on clearnet; allows `ws://*.onion` / `wss://*.onion` only when
///   `is_native_proxy_configured()` is true.
pub(crate) fn is_valid_specialty_relay_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    super::coverage::is_connectable_public_relay_url(trimmed)
}

/// Filter, validate, deduplicate, and bound untrusted `extra_urls` (capped at
/// `max_extra`), then append built-in `default_urls` while honoring E2E isolation
/// and user relay blocklists.
pub(crate) fn collect_bounded_gossip_relay_urls(
    default_urls: &[&str],
    extra_urls: &[String],
    max_extra: usize,
) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut urls: Vec<String> = Vec::new();
    let mut accepted_extra = 0usize;
    for u in extra_urls {
        if accepted_extra >= max_extra {
            break;
        }
        let trimmed = u.trim();
        if trimmed.is_empty()
            || is_blocked_by_e2e(trimmed)
            || super::is_relay_blocked(trimmed)
            || !is_valid_specialty_relay_url(trimmed)
        {
            continue;
        }
        let lower = trimmed.trim_end_matches('/').to_ascii_lowercase();
        if seen.insert(lower) {
            urls.push(trimmed.to_string());
            accepted_extra += 1;
        }
    }
    for &u in default_urls {
        let trimmed = u.trim();
        if trimmed.is_empty()
            || is_blocked_by_e2e(trimmed)
            || super::is_relay_blocked(trimmed)
            || !is_valid_specialty_relay_url(trimmed)
        {
            continue;
        }
        let lower = trimmed.trim_end_matches('/').to_ascii_lowercase();
        if seen.insert(lower) {
            urls.push(trimmed.to_string());
        }
    }
    urls
}

/// Bounded variant of [`ensure_connected_with_capabilities`] for specialty
/// discovery relays where stalling 30s on an offline host degrades UX.
pub async fn ensure_connected_with_capabilities_bounded(
    client: &Client,
    relay_url: &str,
    caps: Option<RelayCapabilities>,
    timeout: Duration,
) -> bool {
    let relay_url = relay_url.trim();
    if is_blocked_by_e2e(relay_url) {
        log::debug!("E2E mode: skipping external specialty relay {}", relay_url);
        return false;
    }
    if !is_valid_specialty_relay_url(relay_url) {
        log::warn!("Rejecting non-public or insecure specialty relay URL: {}", relay_url);
        return false;
    }
    let Ok(url) = RelayUrl::parse(relay_url) else {
        log::warn!("Invalid relay URL: {}", relay_url);
        return false;
    };
    let relays = client.relays().all().await;
    match relays.get(&url) {
        Some(relay) => {
            if relay.status() == RelayStatus::Connected {
                return true;
            }
        }
        None => {
            let add_result = add_specialty_relay(client, url.clone(), caps).await;
            match add_result {
                Ok(true) => log::info!("Added specialty relay: {}", relay_url),
                Ok(false) => log::debug!("Specialty relay already existed: {}", relay_url),
                Err(e) => {
                    log::warn!("Failed to add specialty relay {}: {}", relay_url, e);
                    return false;
                }
            }
        }
    }
    if let Err(e) = client.connect_relay(url.clone()).await {
        log::warn!("Failed to connect to specialty relay {}: {}", relay_url, e);
        return false;
    }
    let relays = client.relays().all().await;
    if let Some(relay) = relays.get(&url) {
        relay.wait_for_connection(timeout).await;
        if relay.status() == RelayStatus::Connected {
            log::info!("Specialty relay connected: {}", relay_url);
            return true;
        }
    }
    log::debug!("Specialty relay connection timeout: {}", relay_url);
    false
}

/// Shared bounded parallel connector for `GOSSIP`-only specialty discovery relay sets.
///
/// Honors E2E relay isolation, user relay blocklists (`is_relay_blocked`),
/// public/TLS URL validation (`is_valid_specialty_relay_url`), and the
/// [`MAX_SPECIALTY_EXTRA_URLS`] bound on caller-supplied `extra_urls`.
pub async fn ensure_gossip_relays_connected_bounded(
    client: &Client,
    default_urls: &[&str],
    extra_urls: &[String],
    timeout: Duration,
) -> Vec<RelayUrl> {
    let urls = collect_bounded_gossip_relay_urls(
        default_urls,
        extra_urls,
        MAX_SPECIALTY_EXTRA_URLS,
    );
    let futs: Vec<_> = urls
        .into_iter()
        .map(|u| async move {
            let ok = ensure_connected_with_capabilities_bounded(
                client,
                &u,
                Some(RelayCapabilities::GOSSIP),
                timeout,
            )
            .await;
            if ok {
                RelayUrl::parse(&u).ok()
            } else {
                None
            }
        })
        .collect();
    futures::future::join_all(futs)
        .await
        .into_iter()
        .flatten()
        .collect()
}

/// Connect NIP-34 discovery relays in parallel with a bounded timeout (`GOSSIP`-only).
#[cfg(feature = "code_hosting")]
pub async fn ensure_code_discovery_relays_connected(
    client: &Client,
    extra_urls: &[String],
    timeout: Duration,
) -> Vec<RelayUrl> {
    ensure_gossip_relays_connected_bounded(client, urls::CODE_DISCOVERY, extra_urls, timeout).await
}

/// Connect NKBIP / knowledge-base discovery relays in parallel (`GOSSIP`-only).
pub async fn ensure_knowledge_relays_connected(
    client: &Client,
    extra_urls: &[String],
    timeout: Duration,
) -> Vec<RelayUrl> {
    ensure_gossip_relays_connected_bounded(client, urls::KNOWLEDGE_BASE, extra_urls, timeout).await
}

/// Connect public starter-pack discovery relays in parallel with a bounded
/// timeout (`GOSSIP`-only). Honors E2E isolation and user relay blocklists.
pub async fn ensure_packs_discovery_relays_connected(
    client: &Client,
    timeout: Duration,
) -> Vec<RelayUrl> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        return RelayUrl::parse(&e2e_url).into_iter().collect();
    }
    ensure_gossip_relays_connected_bounded(client, urls::PACKS_DISCOVERY, &[], timeout).await
}

/// Ensure the Gamestr games directory & leaderboard relay (`wss://relay.gamestr.io`)
/// is registered (`GOSSIP`-only) and connecting, bounded to ~3s.
pub async fn ensure_games_relay_connected(client: &Client) -> Option<String> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        return Some(e2e_url);
    }
    if super::is_relay_blocked(urls::GAMES_GAMESTR) {
        return None;
    }
    let connected = ensure_gossip_relays_connected_bounded(
        client,
        &[urls::GAMES_GAMESTR],
        &[],
        Duration::from_secs(3),
    )
    .await;
    connected.into_iter().next().map(|u| u.to_string())
}

/// Connect Gamestr score mirror relays in parallel with a bounded timeout (`GOSSIP`-only).
pub async fn ensure_games_score_mirrors_connected(
    client: &Client,
    timeout: Duration,
) -> Vec<RelayUrl> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        return RelayUrl::parse(&e2e_url).into_iter().collect();
    }
    ensure_gossip_relays_connected_bounded(client, urls::GAMES_SCORE_MIRRORS, &[], timeout).await
}

/// Connect NIP-54 wiki discovery relays in parallel (`GOSSIP`-only).
#[allow(dead_code)]
pub async fn ensure_wiki_relays_connected(
    client: &Client,
    extra_urls: &[String],
    timeout: Duration,
) -> Vec<RelayUrl> {
    ensure_gossip_relays_connected_bounded(client, urls::WIKI_DISCOVERY, extra_urls, timeout).await
}
/// Ensure video relay is connected (session-persistent, `GOSSIP`-only).
///
/// Uses `RelayCapabilities::GOSSIP` so untargeted home/notification/article
/// `READ` fan-outs never hit this dedicated video relay, while targeted video
/// streams and deep-link lookups reach it directly.
pub async fn ensure_video_relay(client: &Client) -> bool {
    if is_blocked_by_e2e(urls::VIDEO) {
        log::debug!("E2E mode: skipping external video relay {}", urls::VIDEO);
        return false;
    }
    if super::is_relay_blocked(urls::VIDEO) {
        log::debug!("Video relay {} is blocked by user; skipping", urls::VIDEO);
        return false;
    }
    ensure_connected_with_capabilities(client, urls::VIDEO, Some(RelayCapabilities::GOSSIP)).await
}
/// Ensure video relay is connected, bounded by a timeout race.
///
/// `ensure_connected_with_capabilities` internally waits up to 30s for the
/// connection, which would stall callers when the relay is unreachable. This
/// races it against a plain sleep and gives up after `timeout`, returning
/// whether the relay was confirmed connected in time. On timeout the
/// connection attempt itself is unaffected: `Relay::connect` is
/// fire-and-forget (the SDK owns the connection task), so the relay keeps
/// retrying in the pool and later surfaces pick it up once it eventually
/// connects.
pub async fn ensure_video_relay_connected_bounded(client: &Client, timeout: Duration) -> bool {
    use futures::future::{select, Either};
    use futures::pin_mut;

    let ensure_fut = ensure_video_relay(client);
    let sleep_fut = crate::platform::timer::sleep(timeout);
    pin_mut!(ensure_fut, sleep_fut);
    match select(ensure_fut, sleep_fut).await {
        Either::Left((connected, _)) => connected,
        Either::Right(_) => {
            log::warn!(
                "Video relay connection wait exceeded {:?}; proceeding without it",
                timeout
            );
            false
        }
    }
}
/// Ensure the dedicated video relay is registered (`GOSSIP`-only) and
/// connecting, returning its URL for targeted video REQs.
///
/// Honors active E2E override (routing to the local E2E relay) and the user's
/// NIP-51 `BLOCKED_RELAYS` list (returning `None` if blocked). Bounded by
/// `timeout` so unreachable sockets never block video feeds.
pub async fn ensure_video_relay_url(client: &Client, timeout: Duration) -> Option<String> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        log::debug!("E2E mode: routing video relay traffic to {}", e2e_url);
        return Some(e2e_url);
    }
    if super::is_relay_blocked(urls::VIDEO) {
        log::debug!("Video relay {} is blocked by user; skipping", urls::VIDEO);
        return None;
    }
    let Ok(url) = RelayUrl::parse(urls::VIDEO) else {
        log::warn!("Invalid video relay URL: {}", urls::VIDEO);
        return None;
    };
    let already_in_pool = client.relays().all().await.contains_key(&url);
    if !already_in_pool {
        match add_specialty_relay(client, url.clone(), Some(RelayCapabilities::GOSSIP)).await {
            Ok(true) => log::info!("Added GOSSIP-only video specialty relay: {}", urls::VIDEO),
            Ok(false) => {}
            Err(e) => {
                log::warn!("Failed to add video relay {}: {}", urls::VIDEO, e);
                return None;
            }
        }
    }
    if let Err(e) = client.connect_relay(url.clone()).await {
        log::debug!("Video relay connect initiated (may be in-flight): {}", e);
    }
    let start = universal_time::Instant::now();
    loop {
        if client
            .relays()
            .all()
            .await
            .get(&url)
            .is_some_and(|r| r.status().is_connected())
        {
            break;
        }
        if start.elapsed() >= timeout {
            log::debug!(
                "Video relay connection wait exceeded {:?}; proceeding with queued REQ",
                timeout
            );
            break;
        }
        crate::platform::timer::sleep_ms(100).await;
    }
    Some(urls::VIDEO.to_string())
}
/// Ensure GIF relay is connected (session-persistent).
pub async fn ensure_gif_relay(client: &Client) -> bool {
    ensure_connected(client, urls::GIF).await
}
/// Add the dedicated internet radio relay using `RelayCapabilities::GOSSIP` so
/// untargeted READ/WRITE broadcasts never hit its strict kind/tag policy.
///
/// Disables strict SDK subscription verification (`verify_subscriptions(false)`)
/// because its NIP-50 Bleve search endpoint returns up to 100 hits regardless of
/// `Filter::limit`. Signature verification, admission policy limits, and client-side
/// filter matching still run unconditionally.
async fn add_radio_relay(
    client: &Client,
    url: RelayUrl,
) -> Result<bool, nostr_sdk::error::Error> {
    if is_blocked_by_e2e(url.as_str()) {
        log::debug!("E2E mode: skipping external radio relay {}", url);
        return Ok(false);
    }
    let max_latency = if crate::stores::nostr_client::is_native_proxy_configured() {
        None
    } else {
        Some(Duration::from_secs(5))
    };
    client
        .add_relay(url)
        .capabilities(RelayCapabilities::GOSSIP)
        .max_avg_latency(max_latency)
        .verify_subscriptions(false)
        .ban_relay_on_mismatch(false)
        .adjust_retry_interval(true)
        .reconnect(true)
        .await
}

/// Ensure the dedicated internet radio relay (`wss://relay.wavefunc.live`) is in
/// the pool with `GOSSIP`-only capability and connecting.
///
/// Honors active E2E override (routing to the local E2E relay) and the user's
/// NIP-51 `BLOCKED_RELAYS` list (returning `None` if blocked). Bounded ~3s
/// connection wait targets ONLY the radio relay (never short-circuiting on a
/// general default relay), while still letting the SDK queue REQs if the socket
/// is still handshaking.
pub async fn ensure_radio_relay_connected(client: &Client) -> Option<String> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        log::debug!("E2E mode: routing radio relay traffic to {}", e2e_url);
        return Some(e2e_url);
    }
    if super::is_relay_blocked(urls::RADIO) {
        log::debug!("Radio relay {} is blocked by user; skipping", urls::RADIO);
        return None;
    }
    let Ok(url) = RelayUrl::parse(urls::RADIO) else {
        log::warn!("Invalid radio relay URL: {}", urls::RADIO);
        return None;
    };
    crate::services::admission_policy::record_relay_purpose(
        urls::RADIO,
        crate::services::admission_policy::AuthRelayPurpose::Radio,
    );
    let already_in_pool = client.relays().all().await.contains_key(&url);
    if !already_in_pool {
        match add_radio_relay(client, url.clone()).await {
            Ok(true) => log::info!("Added GOSSIP-only radio relay: {}", urls::RADIO),
            Ok(false) => {}
            Err(e) => {
                log::warn!("Failed to add radio relay {}: {}", urls::RADIO, e);
                return None;
            }
        }
    }
    if let Err(e) = client.connect_relay(url.clone()).await {
        log::debug!("Radio relay connect initiated (may be in-flight): {}", e);
    }
    let start = universal_time::Instant::now();
    let timeout = Duration::from_secs(3);
    loop {
        if client
            .relays()
            .all()
            .await
            .get(&url)
            .is_some_and(|r| r.status().is_connected())
        {
            break;
        }
        if start.elapsed() >= timeout {
            log::debug!("Radio relay connection wait exceeded 3s; proceeding with queued REQ");
            break;
        }
        crate::platform::timer::sleep_ms(100).await;
    }
    Some(urls::RADIO.to_string())
}

/// Pure target builder for [`radio_publish_target_relays`] (testable without
/// a Dioxus runtime).
fn build_radio_publish_target_relays(
    e2e_relay: Option<String>,
    user_write_relays: Vec<String>,
    radio_blocked: bool,
) -> Vec<String> {
    if let Some(e2e_url) = e2e_relay {
        return vec![e2e_url];
    }
    let mut relays = if user_write_relays.is_empty() {
        super::DEFAULT_RELAYS
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    } else {
        user_write_relays
    };
    let mut seen: std::collections::HashSet<String> = relays
        .iter()
        .map(|u| crate::services::admission_policy::relay_key(u))
        .collect();
    if !radio_blocked {
        let radio_key = crate::services::admission_policy::relay_key(urls::RADIO);
        if seen.insert(radio_key) {
            relays.push(urls::RADIO.to_string());
        }
    }
    relays
}

/// Build the dual-destination target relay list for radio writes (stations,
/// deletions, favorites lists): user's write relays (or `DEFAULT_RELAYS`) plus
/// `wss://relay.wavefunc.live` (unless blocked or E2E override is active).
pub fn radio_publish_target_relays() -> Vec<String> {
    build_radio_publish_target_relays(
        crate::stores::relay::e2e_override::active_e2e_relay(),
        super::get_write_relays(),
        super::is_relay_blocked(urls::RADIO),
    )
}

/// Query total radio station count (NIP-45 `COUNT`) on the dedicated radio relay.
pub async fn count_radio_stations(
    client: &Client,
    timeout: Duration,
) -> Result<usize, String> {
    let Some(radio_url) = ensure_radio_relay_connected(client).await else {
        return Err("Radio relay unavailable".to_string());
    };
    let parsed = RelayUrl::parse(&radio_url)
        .map_err(|e| format!("Invalid radio relay URL {radio_url}: {e}"))?;
    let relay = client
        .relay(&parsed)
        .await
        .map_err(|e| format!("Radio relay lookup failed: {e}"))?
        .ok_or_else(|| "Radio relay not in pool".to_string())?;
    let filter = Filter::new().kind(Kind::Custom(31237));
    relay
        .count_events(filter, timeout)
        .await
        .map_err(|e| format!("NIP-45 COUNT failed on {radio_url}: {e}"))
}
/// Ensure music relays are connected (session-persistent). These host the bulk
/// of kind-36787 (Nostr music track) events that general-purpose relays lack.
/// The connects run in parallel AND are bounded (~3s): `ensure_connected`
/// waits up to 30s per relay on a cold connect, which used to stall the
/// /music critical path. REQs queue on still-Connecting relays (the pool
/// owns the connect task), so giving up early just means the fetch runs on
/// whatever is connected and picks the music relays up next refresh.
pub async fn ensure_music_relays(client: &Client) -> bool {
    use futures::future::{select, Either};
    use futures::pin_mut;

    let ensure_fut = async {
        let (a, b) = tokio::join!(
            ensure_connected(client, urls::MUSIC_BASSPISTOL),
            ensure_connected(client, urls::MUSIC_NOSTRIA),
        );
        a || b
    };
    let sleep_fut = crate::platform::timer::sleep(Duration::from_secs(3));
    pin_mut!(ensure_fut, sleep_fut);
    match select(ensure_fut, sleep_fut).await {
        Either::Left((connected, _)) => connected,
        Either::Right(_) => {
            log::debug!(
                "Music relay connection wait exceeded 3s; proceeding without them"
            );
            false
        }
    }
}
/// Ensure the Livelier livestream bridge relay is in the pool with `GOSSIP`-only
/// capability and connecting.
///
/// Non-blocking: the SDK's `connect_relay` is fire-and-forget (it early-returns
/// for relays already Connecting/Connected), and targeted fetches queue REQs
/// for still-Connecting relays, so callers never wait on the socket.
///
/// Uses `RelayCapabilities::GOSSIP` (matching radio, attestation, search, and
/// calendar specialty relays): unrelated home/profile/notification READ fan-outs
/// never hit Livelier, while all targeted kind-30311 reads, targeted live
/// subscriptions, and targeted kind-1311 chat publishes succeed
/// (`can_write()` = `WRITE | GOSSIP`).
///
/// Honors active E2E override (returning the local E2E relay) and the user's
/// NIP-51 `BLOCKED_RELAYS` list (returning `None` if blocked).
pub async fn ensure_livestream_relays_connected(client: &Client) -> Option<String> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        log::debug!("E2E mode: routing livestream relay traffic to {}", e2e_url);
        return Some(e2e_url);
    }
    if super::is_relay_blocked(urls::LIVELIER) {
        log::debug!(
            "Livestream specialty relay {} is blocked by user; skipping",
            urls::LIVELIER
        );
        return None;
    }
    let Ok(url) = RelayUrl::parse(urls::LIVELIER) else {
        log::warn!("Invalid Livelier relay URL: {}", urls::LIVELIER);
        return None;
    };
    crate::services::admission_policy::record_relay_purpose(
        urls::LIVELIER,
        crate::services::admission_policy::AuthRelayPurpose::Livestream,
    );
    let already_in_pool = client.relays().all().await.contains_key(&url);
    if !already_in_pool {
        match add_specialty_relay(client, url.clone(), Some(RelayCapabilities::GOSSIP)).await {
            Ok(true) => log::info!("Added GOSSIP-only Livelier livestream relay: {}", urls::LIVELIER),
            Ok(false) => {}
            Err(e) => {
                log::warn!("Failed to add Livelier relay {}: {}", urls::LIVELIER, e);
                return None;
            }
        }
    }
    if let Err(e) = client.connect_relay(url).await {
        log::debug!("Livelier relay connect initiated (may be in-flight): {}", e);
    }
    Some(urls::LIVELIER.to_string())
}
/// Ensure DM inbox relays are connected with privacy-respecting fallback.
///
/// Fallback behavior:
/// - If user configured kind 10050 relays: ONLY use those (privacy-first)
/// - If no 10050 configured: fallback to 10002 → defaults (UX-first)
///
/// This follows NIP-17 privacy requirements: users choose 10050 relays specifically
/// for DM privacy, so we shouldn't leak DM subscriptions to other relays.
///
/// Returns the list of relay URLs that successfully connected.
pub async fn ensure_dm_relays_connected(client: &Client) -> Vec<String> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        log::debug!("E2E mode: routing DM relay traffic to {}", e2e_url);
        return vec![e2e_url];
    }
    // Tier 1: Try kind 10050 DM relays
    let dm_relays_10050 = super::nip65::get_dm_relays_10050_only();
    let user_configured_dm_relays = !dm_relays_10050.is_empty();

    if user_configured_dm_relays {
        log::info!("Trying {} kind 10050 DM relays...", dm_relays_10050.len());
        for url in &dm_relays_10050 {
            crate::services::admission_policy::record_relay_purpose(
                url,
                crate::services::admission_policy::AuthRelayPurpose::DmInbox,
            );
        }
        let connected =
            try_connect_relay_list_with_caps(client, &dm_relays_10050, Some(RelayCapabilities::GOSSIP))
                .await;
        if !connected.is_empty() {
            log::info!(
                "Connected to {} kind 10050 DM relays: {:?}",
                connected.len(),
                connected
            );
            return connected;
        }
        // User explicitly configured DM relays - don't fallback (privacy-first per NIP-17)
        log::warn!(
            "No kind 10050 relays connected. Skipping fallback to preserve DM privacy. \
             User configured {} DM relays but none are reachable.",
            dm_relays_10050.len()
        );
        return Vec::new();
    }

    // No 10050 configured - user hasn't set DM relay preferences, fallback is OK
    log::info!("No kind 10050 relays configured, trying kind 10002...");

    // Tier 2: Fall back to kind 10002 write relays
    let write_relays = super::nip65::get_write_relays();
    if !write_relays.is_empty() {
        log::info!("Trying {} kind 10002 write relays...", write_relays.len());
        let connected = try_connect_relay_list(client, &write_relays).await;
        if !connected.is_empty() {
            log::info!(
                "Connected to {} kind 10002 write relays for DMs: {:?}",
                connected.len(),
                connected
            );
            return connected;
        }
        log::warn!("No kind 10002 relays connected, falling back to defaults...");
    } else {
        log::info!("No kind 10002 relays configured, trying defaults...");
    }

    // Tier 3: Fall back to hardcoded defaults
    let defaults = super::nip65::default_dm_relays();
    for url in &defaults {
        crate::services::admission_policy::record_relay_purpose(
            url,
            crate::services::admission_policy::AuthRelayPurpose::DmInbox,
        );
    }
    log::info!("Trying {} default DM relays...", defaults.len());
    let connected =
        try_connect_relay_list_with_caps(client, &defaults, Some(RelayCapabilities::GOSSIP)).await;
    if !connected.is_empty() {
        log::info!(
            "Connected to {} default DM relays: {:?}",
            connected.len(),
            connected
        );
        return connected;
    }

    log::error!("No DM relays could be connected from any tier!");
    Vec::new()
}

/// Maximum concurrent relay connection attempts to prevent overwhelming WASM event loop
const MAX_CONCURRENT_RELAY_CONNECTIONS: usize = 5;

/// Helper to force connection to a list of relays in parallel with bounded concurrency.
/// Uses ensure_connected which adds to pool + waits for connection.
async fn try_connect_relay_list(client: &Client, relays: &[String]) -> Vec<String> {
    try_connect_relay_list_with_caps(client, relays, None).await
}

async fn try_connect_relay_list_with_caps(
    client: &Client,
    relays: &[String],
    caps: Option<RelayCapabilities>,
) -> Vec<String> {
    use futures::stream::{self, StreamExt};

    stream::iter(relays.iter().cloned())
        .map(|relay_url| {
            let client = client.clone();
            async move {
                if ensure_connected_with_capabilities(&client, &relay_url, caps).await {
                    Some(relay_url)
                } else {
                    None
                }
            }
        })
        .buffer_unordered(MAX_CONCURRENT_RELAY_CONNECTIONS)
        .filter_map(|result| async { result })
        .collect()
        .await
}
/// Ensure search relays are connected (session-persistent).
/// Adds user's search relays (kind 10007) or defaults to the pool and connects them.
/// Returns the list of relay URLs that successfully connected.
///
/// Connects run **in parallel** (bounded) and the whole wait is raced against
/// ~6s: `ensure_connected` waits up to 30s per relay on a cold connect, which
/// previously made the first search stall for up to 30s sequentially. REQs
/// queue on still-Connecting relays (the pool owns the connection task), so
/// giving up early just means this search runs on whatever made it in time;
/// later searches pick the stragglers up (session cache).
///
/// NIP-50 capability gating is **fail-open**: relays whose fetched NIP-11
/// document definitively lacks NIP-50 are dropped, but unknown documents
/// (no CORS / no doc / no `supported_nips` list) stay eligible. NIP-11
/// fetches are kicked here so the docs fill asynchronously for later runs.
pub async fn ensure_search_relays_connected(client: &Client) -> Vec<String> {
    use dioxus::prelude::ReadableExt;
    
    use futures::StreamExt;
    let search_relays = {
        let relays = super::nip65::SEARCH_RELAYS.peek().clone();
        if relays.is_empty() {
            super::nip65::default_search_relays()
        } else {
            relays
        }
    };
    if search_relays.is_empty() {
        return Vec::new();
    }

    // Kick NIP-11 doc fetches (session cache) and fail-open gate on what we
    // already know: only exclude relays that definitively lack NIP-50.
    super::nip11_info::ensure_nip11_for(search_relays.clone());
    let eligible: Vec<String> = search_relays
        .iter()
        .filter(|url| {
            match super::nip11_info::advertises_nip(url, 50) {
                Some(false) => {
                    log::debug!("Search relay {url} advertises no NIP-50 support; skipping");
                    false
                }
                _ => true,
            }
        })
        .cloned()
        .collect();

    // Parallel + bounded: every connect races a ~6s deadline individually
    // (they all run concurrently, so the whole set is bounded by the same
    // ~6s instead of stacking sequentially). REQs queue on still-Connecting
    // relays (the pool owns the connection task), so giving up early just
    // means this search runs on whatever made it in time; later searches
    // pick the stragglers up (session cache).
    const SEARCH_CONNECT_BOUND: Duration = Duration::from_secs(6);
    let outcomes = futures::stream::iter(eligible.clone())
        .map(|url| async move {
            use futures::future::{select, Either};
            use futures::pin_mut;
            let ok = {
                let ensure_fut = ensure_search_relay_connected(client, &url);
                let sleep_fut = crate::platform::timer::sleep(SEARCH_CONNECT_BOUND);
                pin_mut!(ensure_fut, sleep_fut);
                match select(ensure_fut, sleep_fut).await {
                    Either::Left((ok, _)) => ok,
                    Either::Right(_) => {
                        log::warn!("Search relay {url} connection wait exceeded 6s");
                        false
                    }
                }
            };
            (url, ok)
        })
        .buffer_unordered(5)
        .collect::<Vec<(String, bool)>>()
        .await;
    // Preserve `eligible` priority order (e.g. primary WoT relay first, or user's
    // configured kind-10007 order) instead of unordered completion order.
    let connected_set: std::collections::HashSet<String> = outcomes
        .into_iter()
        .filter_map(|(url, ok)| if ok { Some(url) } else { None })
        .collect();
    let connected: Vec<String> = eligible
        .iter()
        .filter(|url| connected_set.contains(*url))
        .cloned()
        .collect();

    if connected.is_empty() {
        log::error!("No search relays could be connected!");
    } else {
        log::info!(
            "Search relays connected: {}/{} - {:?}",
            connected.len(),
            eligible.len(),
            connected
        );
    }
    connected
}

pub mod p2p_urls {
    pub const MOSTRO_DEFAULT_RELAYS: &[&str] = &[
        "wss://mostro-p2p.tech",
        "wss://nos.lol",
        "wss://relay.mostro.network",
    ];
}

/// Marketplace (NIP-99 kind 30402) commerce relays. Chosen by live probe
/// (Oct 2026): each holds 500+ unique product listings the generic READ pool
/// never sees — union across pool + these relays measured 1,431 vs 843
/// unique products (+70%). `nostr.momostr.pw` / `relay.nostr.band` failed
/// connectivity probes and are excluded.
#[cfg_attr(not(feature = "marketplace"), allow(dead_code))]
pub mod marketplace_urls {
    /// Conduit's marketplace relay — primary commerce host.
    pub const CONDUIT: &str = "wss://relay.conduit.market";
    /// Ditto's commerce-flagged relay.
    pub const DITTO: &str = "wss://relay.ditto.pub";
    /// Plebeian Market's marketplace-native relay.
    pub const PLEBEIAN: &str = "wss://relay.plebeian.market";
}

/// Resolve the marketplace commerce relay set.
#[cfg_attr(not(feature = "marketplace"), allow(dead_code))]
pub fn resolve_marketplace_relay_urls() -> Vec<String> {
    [
        marketplace_urls::CONDUIT,
        marketplace_urls::DITTO,
        marketplace_urls::PLEBEIAN,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Add and connect the marketplace commerce relays, returning the
/// added/connecting URL strings.
///
/// These relays are **subscription/fetch targets**: product listings are
/// pulled from them by targeted REQs, the user never publishes to them and
/// they are not directory services. Like every other subscription-target
/// add they get `GOSSIP`-only capabilities: out of the READ pool, so
/// auto-fanout REQs never include them, while targeted fetches reach them
/// directly (`can_read()` includes GOSSIP; pool manual targets bypass
/// capability checks). `add_relay`'s default `READ | WRITE` caps would
/// instead widen every future auto REQ, and `DISCOVERY` is reserved for
/// indexers (kind 0/10002/10050 lookups) — a DISCOVERY-only marketplace
/// relay was exempt from `cleanup_gossip_relays`, so it sat in the pool for
/// the whole session.
/// GOSSIP-only members are evictable by `cleanup_gossip_relays`, which is
/// fine here: every browse calls this again, so the set self-heals (also
/// across client rebuilds). Connections are initiated, not awaited (the SDK
/// queues REQs until the socket opens; per-relay fetch timeouts bound the
/// rest).
#[cfg_attr(not(feature = "marketplace"), allow(dead_code))]
pub async fn ensure_marketplace_relays_connected(client: &Client) -> Vec<String> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        log::debug!("E2E mode: routing marketplace relay traffic to {}", e2e_url);
        return vec![e2e_url];
    }
    let relay_urls = resolve_marketplace_relay_urls();
    let mut all_urls = Vec::with_capacity(relay_urls.len());
    for relay_url in &relay_urls {
        let Ok(url) = RelayUrl::parse(relay_url) else {
            log::warn!("Invalid marketplace relay URL: {}", relay_url);
            continue;
        };
        let relays = client.relays().all().await;
        let already_in_pool = relays.iter().any(|(u, _)| u.as_str() == url.as_str());
        if already_in_pool {
            log::debug!("Marketplace relay already in pool: {}", relay_url);
        } else {
            match client
                .add_relay(url.clone())
                .capabilities(nostr_sdk::relay::RelayCapabilities::GOSSIP)
                .await
            {
                Ok(_) => {
                    log::debug!("Added GOSSIP-only marketplace relay: {}", relay_url);
                }
                Err(e) => {
                    log::warn!("Failed to add marketplace relay {}: {}", relay_url, e);
                    continue;
                }
            }
        }
        if let Err(e) = client.connect_relay(url).await {
            log::debug!(
                "Marketplace relay connect initiated (may already be connecting): {}",
                e
            );
        }
        all_urls.push(relay_url.clone());
    }
    all_urls
}

/// Ensure the dedicated Attestations & Trusted Lists relay (`wss://relay.attestr.xyz`)
/// is in the pool with **`RelayCapabilities::GOSSIP`** only (never `READ | WRITE`)
/// and connecting.
///
/// Honors active E2E override (routing to the local E2E relay) and the user's
/// NIP-51 `BLOCKED_RELAYS` list (returning `None` if blocked). Bounded ~3s
/// connection poll avoids stalling callers on cold starts while still allowing
/// the SDK to queue REQs on a connecting socket.
pub async fn ensure_attestation_relay_connected(client: &Client) -> Option<String> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        log::debug!("E2E mode: routing attestation relay traffic to {}", e2e_url);
        return Some(e2e_url);
    }
    if super::is_relay_blocked(urls::ATTESTATION) {
        log::debug!("Attestation relay {} is blocked by user; skipping", urls::ATTESTATION);
        return None;
    }
    let Ok(url) = RelayUrl::parse(urls::ATTESTATION) else {
        log::warn!("Invalid attestation relay URL: {}", urls::ATTESTATION);
        return None;
    };
    crate::services::admission_policy::record_relay_purpose(
        urls::ATTESTATION,
        crate::services::admission_policy::AuthRelayPurpose::Attestation,
    );
    let already_in_pool = client.relays().all().await.contains_key(&url);
    if !already_in_pool {
        match add_specialty_relay(client, url.clone(), Some(RelayCapabilities::GOSSIP)).await {
            Ok(true) => log::info!("Added GOSSIP-only attestation relay: {}", urls::ATTESTATION),
            Ok(false) => {}
            Err(e) => {
                log::warn!("Failed to add attestation relay {}: {}", urls::ATTESTATION, e);
                return None;
            }
        }
    }
    if let Err(e) = client.connect_relay(url.clone()).await {
        log::debug!("Attestation relay connect initiated (may be in-flight): {}", e);
    }
    let start = universal_time::Instant::now();
    let timeout = Duration::from_secs(3);
    loop {
        if client
            .relays()
            .all()
            .await
            .get(&url)
            .is_some_and(|r| r.status().is_connected())
        {
            break;
        }
        if start.elapsed() >= timeout {
            log::debug!("Attestation relay connection wait exceeded 3s; proceeding with queued REQ");
            break;
        }
        crate::platform::timer::sleep_ms(100).await;
    }
    Some(urls::ATTESTATION.to_string())
}

/// Add and connect an explicit set of P2P daemon relays (`RelayCapabilities::GOSSIP`,
/// `SleepWhenIdle::Disabled`), honoring active E2E override and the user's NIP-51
/// `BLOCKED_RELAYS` list. Returns canonical URL strings confirmed to be in the pool.
#[cfg_attr(not(feature = "mostro"), allow(dead_code))]
pub async fn ensure_p2p_relays_connected_for(
    client: &Client,
    relay_urls: &[String],
) -> Vec<String> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        log::debug!("E2E mode: routing P2P relay traffic to {}", e2e_url);
        return vec![e2e_url];
    }
    if relay_urls.is_empty() {
        log::warn!("No P2P relay URLs provided");
        return Vec::new();
    }
    let existing_relays = client.relays().all().await;
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut all_urls = Vec::with_capacity(relay_urls.len());
    for relay_url in relay_urls {
        let trimmed = relay_url.trim();
        if trimmed.is_empty() {
            continue;
        }
        if super::is_relay_blocked(trimmed) {
            log::debug!("Skipping user-blocked P2P relay {}", trimmed);
            continue;
        }
        let Ok(url) = RelayUrl::parse(trimmed) else {
            log::warn!("Invalid P2P relay URL: {}", trimmed);
            continue;
        };
        let canonical = url.to_string();
        if !seen.insert(canonical.clone()) {
            continue;
        }
        crate::services::admission_policy::record_relay_purpose(
            &canonical,
            crate::services::admission_policy::AuthRelayPurpose::P2p,
        );
        if existing_relays.contains_key(&url) {
            log::debug!("P2P relay already in pool: {}", canonical);
        } else {
            match add_p2p_relay(client, url.clone()).await {
                Ok(true) => {
                    log::info!("Added P2P relay to pool: {}", canonical);
                }
                Ok(false) => {
                    log::debug!("P2P relay already existed: {}", canonical);
                }
                Err(e) => {
                    log::warn!("Failed to add P2P relay {}: {}", canonical, e);
                    continue;
                }
            }
        }
        if let Err(e) = client.connect_relay(url.clone()).await {
            log::debug!(
                "P2P relay connect initiated (may already be connecting): {}",
                e
            );
        }
        all_urls.push(canonical);
    }
    if all_urls.is_empty() {
        log::warn!("No P2P relays could be added from: {:?}", relay_urls);
    } else {
        log::debug!(
            "P2P relays added/connecting: {}/{} - {:?}",
            all_urls.len(),
            relay_urls.len(),
            all_urls
        );
    }
    all_urls
}

#[cfg_attr(not(feature = "mostro"), allow(dead_code))]
pub async fn ensure_p2p_relays_connected(client: &Client) -> Vec<String> {
    let relay_urls = resolve_p2p_relay_urls();
    ensure_p2p_relays_connected_for(client, &relay_urls).await
}

#[cfg_attr(not(feature = "mostro"), allow(dead_code))]
pub fn resolve_p2p_relay_urls() -> Vec<String> {
    #[cfg(feature = "mostro")]
    if let Some(relays) = crate::lifecycle::p2p_relay_urls() {
        return relays;
    }
    p2p_urls::MOSTRO_DEFAULT_RELAYS
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// Ensure an event discovery relay is added with strict `RelayCapabilities::GOSSIP`
/// (never polluting untargeted READ/WRITE pool traffic) and connected within
/// `timeout`. Honors active E2E override and the user's NIP-51 `BLOCKED_RELAYS`.
pub async fn ensure_event_relay_connected_bounded(
    client: &Client,
    relay_url: &str,
    timeout: Duration,
) -> Option<RelayUrl> {
    use futures::future::{select, Either};
    use futures::pin_mut;

    if is_blocked_by_e2e(relay_url) {
        log::debug!("E2E mode: skipping external event relay {}", relay_url);
        return None;
    }
    if super::pool::is_relay_blocked(relay_url) {
        log::debug!("Skipping user-blocked event relay {}", relay_url);
        return None;
    }
    let normalized = crate::utils::relay::upgrade_to_secure_relay_url(relay_url);
    if !super::coverage::is_connectable_relay_url(&normalized) {
        log::warn!("Skipping unconnectable event relay {}", relay_url);
        return None;
    }
    let url = RelayUrl::parse(&normalized).ok()?;
    let ensure_fut = ensure_connected_with_capabilities(
        client,
        &normalized,
        Some(RelayCapabilities::GOSSIP),
    );
    let sleep_fut = crate::platform::timer::sleep(timeout);
    pin_mut!(ensure_fut, sleep_fut);
    match select(ensure_fut, sleep_fut).await {
        Either::Left((true, _)) => Some(url),
        Either::Left((false, _)) => None,
        Either::Right(_) => {
            log::debug!(
                "Event relay {} connection wait exceeded {:?}; continuing without waiting",
                url,
                timeout
            );
            // Return the parsed URL if it is already in the pool so targeted
            // queries can still reuse it once connected, or None if not added.
            let relays = client.relays().all().await;
            relays.contains_key(&url).then_some(url)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_radio_publish_target_relays_includes_radio_deduped() {
        let radio_key = crate::services::admission_policy::relay_key(urls::RADIO);

        // Fallback to DEFAULT_RELAYS + urls::RADIO when user has no write relays.
        let defaults = build_radio_publish_target_relays(None, Vec::new(), false);
        assert_eq!(
            defaults
                .iter()
                .filter(|u| crate::services::admission_policy::relay_key(u) == radio_key)
                .count(),
            1
        );

        // Deduplicates when user already lists the radio relay (with trailing slash).
        let deduped = build_radio_publish_target_relays(
            None,
            vec![
                "wss://relay.damus.io".to_string(),
                format!("{}/", urls::RADIO),
            ],
            false,
        );
        assert_eq!(deduped.len(), 2);

        // Honors BLOCKED_RELAYS.
        let blocked = build_radio_publish_target_relays(
            None,
            vec!["wss://relay.damus.io".to_string()],
            true,
        );
        assert_eq!(blocked, vec!["wss://relay.damus.io".to_string()]);

        // Honors active E2E override exclusively.
        let e2e = build_radio_publish_target_relays(
            Some("ws://127.0.0.1:8080".to_string()),
            vec!["wss://relay.damus.io".to_string()],
            false,
        );
        assert_eq!(e2e, vec!["ws://127.0.0.1:8080".to_string()]);
    }

    #[test]
    fn test_specialty_relay_validation_rejects_ssrf_and_cleartext() {
        for bad in [
            "",
            "ws://127.0.0.1:8080",
            "wss://127.0.0.1:8080",
            "wss://169.254.169.254",
            "ws://10.0.0.1",
            "wss://192.168.1.5",
            "wss://[::ffff:127.0.0.1]",
            "wss://[::ffff:169.254.169.254]",
            "wss://localhost.",
            "wss://printer.local",
            "ws://public.example",
            "wss://user:pass@relay.example.com",
            "http://relay.example.com",
            "not-a-url",
        ] {
            assert!(
                !is_valid_specialty_relay_url(bad),
                "expected specialty relay validator to reject {bad}"
            );
        }
        assert!(is_valid_specialty_relay_url("wss://relay.example.com"));
        assert!(is_valid_specialty_relay_url("wss://thecitadel.nostr1.com/"));
    }

    #[test]
    fn test_collect_bounded_gossip_relay_urls_caps_and_filters_extra_urls() {
        let mut extras = vec![
            "ws://127.0.0.1:8080".to_string(),
            "wss://169.254.169.254".to_string(),
            "ws://10.0.0.1".to_string(),
            "wss://[::ffff:127.0.0.1]".to_string(),
            "ws://public.example".to_string(),
        ];
        for i in 1..=10 {
            extras.push(format!("wss://hint-{i}.example.com"));
        }
        // Duplicate with trailing slash should not consume an extra slot.
        extras.insert(6, "wss://hint-1.example.com/".to_string());

        let defaults = &["wss://thecitadel.nostr1.com", "wss://theforest.nostr1.com"];
        let selected = collect_bounded_gossip_relay_urls(defaults, &extras, MAX_SPECIALTY_EXTRA_URLS);

        // Exactly 6 valid extras + 2 defaults.
        assert_eq!(selected.len(), MAX_SPECIALTY_EXTRA_URLS + defaults.len());
        for i in 1..=MAX_SPECIALTY_EXTRA_URLS {
            assert!(selected.contains(&format!("wss://hint-{i}.example.com")));
        }
        assert!(!selected.contains(&"wss://hint-7.example.com".to_string()));
        assert!(selected.contains(&"wss://thecitadel.nostr1.com".to_string()));
        assert!(selected.contains(&"wss://theforest.nostr1.com".to_string()));
    }
}
