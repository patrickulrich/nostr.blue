//! Mostro daemon discovery via kind 38385 info events.
//!
//! Queries connected P2P specialty relays + configured read relays for kind
//! 38385 events tagged `#y=mostro` + `#z=info` and counts **active Pending**
//! kind-38383 orders per daemon.

use nostrblue_protocol::CompactSortExt;
use std::collections::{HashMap, HashSet};

use nostr::prelude::*;
use nostr_sdk::prelude::{Kind as NostrKind, SingleLetterTag};

use super::communities::find_by_pubkey;
use super::node_config::{MostroNodeConfig, MostroNodeInfo, MOSTRO_NODE_INFO};

#[derive(Clone)]
pub struct DiscoveredDaemon {
    pub pubkey: String,
    pub info: MostroNodeInfo,
    /// True if `info` came from a real verified kind-38385 event (not a fallback default).
    pub has_info_event: bool,
    /// Authoritative kind-38385 `event.created_at` timestamp (0 when `has_info_event == false`).
    pub info_created_at: u64,
    pub order_count: usize,
    pub is_trusted: bool,
    pub community_label: Option<&'static str>,
}

fn is_onion_host(parsed: &nostr::types::url::Url) -> bool {
    parsed
        .host_str()
        .is_some_and(|h| h.strip_suffix('.').unwrap_or(h).to_ascii_lowercase().ends_with(".onion"))
}

/// Validate a list of manually configured relay URLs (Settings): permits `wss://`
/// (public or local), `ws://localhost` / `ws://127.0.0.1` / `ws://::1` for local dev,
/// and `ws://*.onion` when a native SOCKS5/Tor proxy is active. Always rejects
/// embedded URL credentials (`user:pass@`).
pub fn validate_daemon_relays(relays: &[String]) -> Result<Vec<String>, String> {
    if relays.is_empty() {
        return Err("At least one relay URL is required".to_string());
    }
    let allow_onion = crate::stores::nostr_client::is_native_proxy_configured();
    let mut cleaned = Vec::new();
    for raw in relays {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed = nostr::types::url::Url::parse(trimmed)
            .map_err(|_| format!("Invalid relay URL: {trimmed}"))?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(format!(
                "Relay URL must not contain embedded credentials (got {trimmed})"
            ));
        }
        let scheme = parsed.scheme();
        let host = parsed.host_str().unwrap_or_default();
        let onion = is_onion_host(&parsed);
        let allowed = if onion {
            allow_onion && matches!(scheme, "ws" | "wss")
        } else {
            scheme == "wss"
                || (scheme == "ws" && matches!(host, "localhost" | "127.0.0.1" | "::1"))
        };
        if !allowed {
            return Err(format!(
                "Relay URL must use wss:// (got {trimmed})"
            ));
        }
        let normalized = parsed.to_string();
        if !cleaned.iter().any(|existing| existing == &normalized) {
            cleaned.push(normalized);
        }
    }
    if cleaned.is_empty() {
        return Err("At least one valid wss:// relay URL is required".to_string());
    }
    Ok(cleaned)
}

/// Filter-and-keep validator for untrusted NIP-65 (kind 10002) daemon relay
/// lists (`H6`): skips unusable entries (e.g. `.onion` without Tor/SOCKS5,
/// loopback/private/link-local IPs, embedded credentials, blocked relays)
/// instead of discarding sibling valid `wss://` relays.
pub fn validate_nip65_daemon_relays_with_proxy(
    relays: &[String],
    allow_onion: bool,
) -> Result<Vec<String>, String> {
    let mut cleaned = Vec::new();
    for raw in relays {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(parsed) = nostr::types::url::Url::parse(trimmed) else {
            continue;
        };
        if !parsed.username().is_empty() || parsed.password().is_some() {
            continue;
        }
        let scheme = parsed.scheme();
        let onion = is_onion_host(&parsed);
        let is_e2e = crate::stores::relay::e2e_override::is_active_e2e_relay_url(parsed.as_str());
        if onion {
            if !allow_onion || !matches!(scheme, "ws" | "wss") {
                continue;
            }
        } else {
            let scheme_ok = scheme == "wss" || (scheme == "ws" && is_e2e);
            if !scheme_ok {
                continue;
            }
            if !crate::utils::relay::is_public_relay_url(parsed.as_str()) {
                continue;
            }
        }
        if crate::stores::relay::is_relay_blocked(parsed.as_str()) {
            continue;
        }
        let normalized = parsed.to_string();
        if !cleaned.iter().any(|existing| existing == &normalized) {
            cleaned.push(normalized);
        }
    }
    if cleaned.is_empty() {
        return Err("No usable public relays in NIP-65 relay list".to_string());
    }
    Ok(cleaned)
}

/// Filter-and-keep validator for NIP-65 daemon relays using the live native
/// SOCKS5/Tor proxy configuration (`H6`).
pub fn validate_nip65_daemon_relays(relays: &[String]) -> Result<Vec<String>, String> {
    validate_nip65_daemon_relays_with_proxy(
        relays,
        crate::stores::nostr_client::is_native_proxy_configured(),
    )
}

async fn fetch_targeted_or_auto(filter: Filter) -> Result<Vec<Event>, String> {
    let client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;

    let mut relay_strings: Vec<String> = crate::stores::relay::specialty::resolve_p2p_relay_urls();
    // Always include the canonical Mostro default relays so discovery works
    // even when the user's current daemon uses a private/single relay.
    for default_url in crate::relay::p2p_urls::MOSTRO_DEFAULT_RELAYS {
        if !relay_strings.iter().any(|r| r == default_url) {
            relay_strings.push(default_url.to_string());
        }
    }

    let connected = crate::stores::relay::specialty::ensure_p2p_relays_connected_for(
        &client,
        &relay_strings,
    )
    .await;
    let targets: Vec<(nostr::types::RelayUrl, Vec<Filter>)> = connected
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .map(|u| (u, vec![filter.clone()]))
        .collect();

    let had_targets = !targets.is_empty();
    let targeted_fut = async {
        if targets.is_empty() {
            Ok::<Vec<Event>, String>(Vec::new())
        } else {
            crate::stores::nostr_client::fetch_with_client(
                &client,
                crate::stores::nostr_client::FetchTarget::Targeted(targets),
                crate::stores::nostr_client::FetchProfile::Discovery,
            )
            .await
            .map(|events| events.into_iter().collect())
            .map_err(|e| e.to_string())
        }
    };
    let auto_fut = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
        crate::stores::nostr_client::FetchProfile::Discovery,
    );

    let (targeted_res, auto_res) = futures::future::join(targeted_fut, auto_fut).await;
    let mut merged: HashMap<EventId, Event> = HashMap::new();
    let mut targeted_err: Option<String> = None;
    let mut auto_err: Option<String> = None;
    match targeted_res {
        Ok(events) => {
            for ev in events {
                merged.insert(ev.id, ev);
            }
        }
        Err(e) => targeted_err = Some(e),
    }
    match auto_res {
        Ok(events) => {
            for ev in events {
                merged.insert(ev.id, ev);
            }
        }
        Err(e) => auto_err = Some(e.to_string()),
    }
    // Propagate failure when BOTH targeted and auto paths failed (or auto failed
    // with no targeted relays) instead of silently masking total offline failure (`M14`).
    if auto_err.is_some() && (!had_targets || targeted_err.is_some()) {
        return Err(targeted_err
            .or(auto_err)
            .unwrap_or_else(|| "Discovery relay fetch failed".to_string()));
    }
    Ok(merged.into_values().collect())
}

pub async fn discover_daemons() -> Result<Vec<DiscoveredDaemon>, String> {
    let now_secs = crate::platform::timestamp::now_secs();
    let lookback = now_secs.saturating_sub(72 * 3600);

    let info_filter = Filter::new()
        .kind(NostrKind::Custom(38385))
        .custom_tag(SingleLetterTag::from_char('y').unwrap(), "mostro")
        .custom_tag(SingleLetterTag::from_char('z').unwrap(), "info")
        .limit(80);

    // Intentionally omit `#s = "pending"` on the relay filter so closed/canceled
    // revisions are fetched too and supersede stale `pending` events client-side.
    let order_filter = Filter::new()
        .kind(Kind::PeerToPeerOrder)
        .custom_tag(SingleLetterTag::from_char('z').unwrap(), "order")
        .since(Timestamp::from(lookback))
        .limit(500);

    let (info_result, order_result) = futures::join!(
        fetch_targeted_or_auto(info_filter),
        fetch_targeted_or_auto(order_filter),
    );

    let info_events = info_result?;
    let order_events = order_result?;

    log::info!(
        "Daemon discovery: found {} info events, {} order events",
        info_events.len(),
        order_events.len()
    );

    // Deduplicate replaceable kind-38383 events by (pubkey, d-tag) using NIP-01
    // tie-breaker `(created_at DESC, event.id ASC)`, then count ONLY active
    // non-expired `Pending` orders.
    let latest_orders = super::reconciliation::dedup_replaceable_events(order_events);

    let mut order_counts: HashMap<String, usize> = HashMap::new();
    for event in &latest_orders {
        if let Ok(parsed) = crate::utils::nip69::parse_p2p_order(event)
            && parsed.is_active_at(now_secs)
        {
            *order_counts.entry(parsed.pubkey).or_insert(0) += 1;
        }
    }

    let mut by_pubkey: HashMap<String, (i64, MostroNodeInfo)> = HashMap::new();
    for event in &info_events {
        let pk = event.pubkey.to_hex();
        let existing = by_pubkey.get(&pk).map(|(ts, _)| *ts).unwrap_or(0);
        if event.created_at.as_secs() as i64 > existing
            && let Some(info) = MostroNodeInfo::from_event(event)
        {
            by_pubkey.insert(pk, (event.created_at.as_secs() as i64, info));
        }
    }

    // Ensure every trusted community node appears in the list even if its
    // kind-38385 event wasn't cached on the current relay set yet.
    let seen_pks: HashSet<String> = by_pubkey.keys().cloned().collect();
    let mut daemons: Vec<DiscoveredDaemon> = by_pubkey
        .into_iter()
        .map(|(pk, (ts, info))| {
            let community = find_by_pubkey(&pk);
            crate::stores::profiles::queue_profile_request(pk.clone());
            DiscoveredDaemon {
                pubkey: pk.clone(),
                order_count: order_counts.get(&pk).copied().unwrap_or(0),
                is_trusted: community.is_some(),
                community_label: community.map(|c| c.region),
                info,
                has_info_event: true,
                info_created_at: ts.max(0) as u64,
            }
        })
        .collect();

    for community in super::communities::COMMUNITIES {
        if !seen_pks.contains(community.pubkey) {
            crate::stores::profiles::queue_profile_request(community.pubkey.to_string());
            daemons.push(DiscoveredDaemon {
                pubkey: community.pubkey.to_string(),
                order_count: order_counts.get(community.pubkey).copied().unwrap_or(0),
                is_trusted: true,
                community_label: Some(community.region),
                info: MostroNodeInfo::default(),
                has_info_event: false,
                info_created_at: 0,
            });
        }
    }

    daemons.sort_compact_by(|a, b| match (a.is_trusted, b.is_trusted) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => b.order_count.cmp(&a.order_count),
    });

    log::info!("Discovered {} unique Mostro daemons", daemons.len());
    // Best-effort parallel kind-38389 health telemetry hydration for discovered daemons.
    let health_pks: Vec<PublicKey> = daemons
        .iter()
        .filter_map(|d| PublicKey::from_hex(&d.pubkey).ok())
        .collect();
    if !health_pks.is_empty() {
        let mut health_relays = crate::stores::relay::specialty::resolve_p2p_relay_urls();
        if let Some(cfg) = super::node_config::try_get() {
            for r in cfg.relays {
                if !health_relays.iter().any(|existing| existing == &r) {
                    health_relays.push(r);
                }
            }
        }
        super::health_store::fetch_health_for_daemons(&health_pks, &health_relays).await;
    }
    Ok(daemons)
}

/// Unified canonical daemon switcher used by Discovery, Settings, and Deep Links.
///
/// - Validates daemon pubkey and `wss://` relays.
/// - When switching to a *different* daemon: enforces the active-trade &
///   unclaimed-bond guard (unless `force == true`), clears daemon-scoped caches
///   (`MOSTRO_NODE_INFO`, `DISPUTES`, `RATINGS`, `OWN_REPUTATION`, `MOSTRO_RATES`,
///   `RESTORE_STATE`), persists the new config, connects relays, fetches a fresh
///   kind-38385 info event if `info` is `None`, and restarts background monitors.
/// - When saving config for the *same* daemon: preserves all cached capabilities
///   (`pow`, `pow_first_contact`, `serbero`, `escrow_mode`, etc.) and reconnects relays.
pub async fn switch_active_daemon(
    target: MostroNodeConfig,
    info: Option<MostroNodeInfo>,
    force: bool,
) -> Result<(), String> {
    switch_active_daemon_with_ts(target, info, None, force).await
}

async fn switch_active_daemon_with_ts(
    mut target: MostroNodeConfig,
    mut info: Option<MostroNodeInfo>,
    mut info_created_at: Option<u64>,
    force: bool,
) -> Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    target.relays = validate_daemon_relays(&target.relays)?;
    let target_pk = super::helpers::parse_node_pubkey(&target.pubkey)?;
    target.pubkey = target_pk.to_hex();

    let prev_cfg = super::node_config::try_get();
    let daemon_changed = prev_cfg.as_ref().is_some_and(|prev| {
        !prev.pubkey.is_empty() && !prev.pubkey.eq_ignore_ascii_case(&target.pubkey)
    });

    if daemon_changed && !force {
        let now = crate::platform::timestamp::now_secs() as i64;
        let active_count = super::trade_store::active_trades_for_daemon().len();
        let unclaimed_bonds = super::trade_store::all_trades_for_daemon()
            .into_iter()
            .filter(|t| t.has_unpaid_bond_claim(now))
            .count();
        if active_count > 0 || unclaimed_bonds > 0 {
            return Err(format!(
                "Cannot switch daemons: you have {active_count} active trade(s) and {unclaimed_bonds} unclaimed bond payout(s) on the current daemon. Complete or cancel them first."
            ));
        }
    }

    // When switching without a pre-fetched kind-38385 info event, verify the
    // target daemon's capabilities & protocol version BEFORE wiping caches or
    // persisting the switch (`M5`).
    let mut fetched_event_for_apply: Option<Event> = None;
    if info.is_none() {
        if let Some((ev_ts, fetched_info, ev)) =
            super::client::fetch_daemon_info_event(target_pk, &target.relays).await
        {
            if !crate::stores::auth_store::session_current(session_gen) {
                return Err("Account session changed during daemon switch".to_string());
            }
            info = Some(fetched_info);
            info_created_at = Some(ev_ts);
            fetched_event_for_apply = Some(ev);
        } else if !crate::stores::auth_store::session_current(session_gen) {
            return Err("Account session changed during daemon switch".to_string());
        }
    }

    if let Some(ref fresh_info) = info
        && let Some(reason) = fresh_info.unsupported_protocol_reason()
    {
        return Err(format!("Cannot switch to this daemon: {reason}"));
    }

    if !daemon_changed
        && info.is_none()
        && let Some(ref prev) = prev_cfg
    {
        target.copy_capabilities_from(prev);
    }
    if let Some(ref fresh_info) = info {
        target.apply_info(fresh_info);
        // Stamp `info_updated_at` from the kind-38385 event's authoritative
        // `created_at` (or 0 when unknown) — never local `now_secs()`, which
        // would reject valid daemon updates on a clock-skewed device (`M5`).
        target.info_updated_at = info_created_at.unwrap_or(0);
    }

    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed during daemon switch".to_string());
    }

    super::save_node_config(target.clone()).await?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Ok(());
    }

    if daemon_changed {
        *MOSTRO_NODE_INFO.write() = info.clone();
        super::dispute_store::clear_all();
        super::solver_dms::clear_memory();
        super::pending_retry::clear();
        super::ratings::clear_ratings();
        super::restore::reset();
        super::restore::clear_own_reputation();
        crate::services::payments::btc_price::clear_mostro_rates();
    } else if let Some(ref fresh_info) = info {
        *MOSTRO_NODE_INFO.write() = Some(fresh_info.clone());
    }

    if let Some(ref ev) = fetched_event_for_apply {
        super::node_config::update_pow_from_event(ev);
    }

    super::client::ensure_node_relays_connected().await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Ok(());
    }
    if info.is_none() {
        let _ = super::client::fetch_and_apply_daemon_info(target_pk, &target.relays).await;
    }
    if !crate::stores::auth_store::session_current(session_gen) {
        return Ok(());
    }
    if daemon_changed {
        super::client::restart_monitors_for_daemon_switch().await;
    }

    Ok(())
}

pub async fn switch_to_daemon_with_force(
    daemon: &DiscoveredDaemon,
    force: bool,
) -> Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    if daemon.has_info_event
        && let Some(reason) = daemon.info.unsupported_protocol_reason()
    {
        return Err(format!("Cannot switch to this daemon: {reason}"));
    }

    let pk = daemon.pubkey.clone();
    let relays = fetch_daemon_relays(&pk).await?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed during daemon switch".to_string());
    }

    let label = daemon
        .community_label
        .map(|s| s.to_string())
        .or_else(|| daemon.info.instance_name.clone())
        .or_else(|| daemon.info.lnd_node_alias.clone());

    let cfg = MostroNodeConfig::new(pk, relays, label)?;
    let verified_info = daemon.has_info_event.then(|| daemon.info.clone());
    let verified_ts = daemon.has_info_event.then_some(daemon.info_created_at);
    switch_active_daemon_with_ts(cfg, verified_info, verified_ts, force).await
}

async fn fetch_daemon_relays(pubkey_hex: &str) -> Result<Vec<String>, String> {
    let pk = PublicKey::from_hex(pubkey_hex)
        .or_else(|_| PublicKey::from_bech32(pubkey_hex))
        .map_err(|e| format!("Bad daemon pubkey: {e}"))?;

    let filter = Filter::new()
        .author(pk)
        .kind(NostrKind::Custom(10002))
        .limit(1);

    let indexer_fut = async {
        if let Some(client) = crate::stores::nostr_client::get_client() {
            crate::stores::relay::nip65::fetch_events_from_indexers(
                &client,
                filter.clone(),
                std::time::Duration::from_secs(5),
            )
            .await
            .unwrap_or_default()
        } else {
            Vec::new()
        }
    };
    let p2p_fut = async { fetch_targeted_or_auto(filter.clone()).await.unwrap_or_default() };
    let (mut events, p2p_events) = futures::future::join(indexer_fut, p2p_fut).await;
    events.extend(p2p_events);

    if let Some(event) = events
        .iter()
        .filter(|e| e.pubkey == pk && e.verify().is_ok())
        .max_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| b.id.cmp(&a.id)))
    {
        let raw_relays: Vec<String> = event
            .tags
            .iter()
            .filter_map(|t| {
                let slice = t.as_slice();
                if slice.first().map(|s| s.as_str()) == Some("r") {
                    slice.get(1).cloned()
                } else {
                    None
                }
            })
            .collect();
        if let Ok(valid_relays) = validate_nip65_daemon_relays(&raw_relays) {
            return Ok(valid_relays);
        }
    }

    if let Some(community) = find_by_pubkey(pubkey_hex) {
        return Ok(community.relays.iter().map(|s| s.to_string()).collect());
    }

    Err(format!(
        "Could not determine relays for daemon {pubkey_hex}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_daemon_relays_accepts_wss_and_localhost_rejects_insecure() {
        let ok = validate_daemon_relays(&[
            "wss://relay.mostro.network".to_string(),
            "wss://relay.mostro.network".to_string(),
            "ws://localhost:7777".to_string(),
        ])
        .unwrap();
        assert_eq!(ok.len(), 2);

        assert!(validate_daemon_relays(&[]).is_err());
        assert!(validate_daemon_relays(&["http://relay.example.com".to_string()]).is_err());
        assert!(validate_daemon_relays(&["ws://evil.example.com".to_string()]).is_err());
        assert!(
            validate_daemon_relays(&["wss://user:pass@relay.example.com".to_string()]).is_err()
        );
    }

    #[test]
    fn validate_nip65_daemon_relays_filters_and_keeps_valid_relays_and_gates_onion() {
        let raw = vec![
            "wss://relay.mostro.network".to_string(),
            "ws://insecure.example.com".to_string(),
            "wss://127.0.0.1:8080".to_string(),
            "wss://10.0.0.5".to_string(),
            "wss://user:secret@relay.bad.example".to_string(),
            "ws://examplemostro123456.onion".to_string(),
        ];

        // Without Tor/SOCKS5 proxy, `.onion` and unsafe relays are dropped while valid `wss://` survives.
        let clearnet = validate_nip65_daemon_relays_with_proxy(&raw, false).unwrap();
        assert_eq!(clearnet, vec!["wss://relay.mostro.network/".to_string()]);

        // With Tor/SOCKS5 proxy configured, `.onion` is preserved alongside valid `wss://`.
        let proxied = validate_nip65_daemon_relays_with_proxy(&raw, true).unwrap();
        assert_eq!(proxied.len(), 2);
        assert!(proxied.iter().any(|u| u.contains("relay.mostro.network")));
        assert!(proxied.iter().any(|u| u.contains(".onion")));
    }
}
