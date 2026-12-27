//! Mostro deep link handler.
//!
//! Phase 11: handles `mostro:` URL scheme deep links that arrive from:
//! - Web: hash fragment (`#mostro:{order_id}?relays=...&mostro=...`)
//! - Android: intent filter (`mostro://...`)
//! - Desktop: protocol handler (`mostro://...`)
//!
//! Routing:
//! - If the `mostro` param matches the currently-selected daemon → navigate
//!   directly to `P2POrderDetail`.
//! - If different → show a toast suggesting the user switch daemons, then
//!   navigate.
//! - If the order can't be found (relay fetch returns nothing in 10s) →
//!   show "Order unavailable" toast.

use crate::utils::event::{build_naddr};
use nostr::prelude::*;

use crate::stores::mostro::source_tag::ParsedSourceTag;

/// Parse a `mostro:` or `mostro://` URL into structured deep-link data.
///
/// Accepts both `mostro:{order_id}?...` (source-tag format) and
/// `mostro://{order_id}?...` (URL-scheme format with `//`).
/// Returns `None` for any parse failure.
pub fn parse_mostro_url(url: &str) -> Option<ParsedSourceTag> {
    let url = url.trim();

    // Accept both `mostro:` and `mostro://` prefixes.
    let after_scheme = url
        .strip_prefix("mostro://")
        .or_else(|| url.strip_prefix("mostro:"))?;

    // Reuse the source-tag parser which handles `id?params` format.
    crate::stores::mostro::source_tag::parse_source_tag(
        &format!("mostro:{after_scheme}"),
    )
}

/// Filter deep-link relay URLs to valid, non-blocked, public WebSocket relays
/// with no embedded credentials.
pub fn filter_valid_deeplink_relays(relays: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in relays {
        let trimmed = raw.trim();
        let Ok(parsed) = url::Url::parse(trimmed) else {
            continue;
        };
        if !parsed.username().is_empty() || parsed.password().is_some() {
            continue;
        }
        let is_onion = parsed
            .host_str()
            .is_some_and(|h| h.strip_suffix('.').unwrap_or(h).to_ascii_lowercase().ends_with(".onion"));
        let is_e2e = crate::stores::relay::e2e_override::is_active_e2e_relay_url(parsed.as_str());
        match parsed.scheme() {
            "wss" => {}
            "ws" if is_onion || is_e2e => {}
            _ => continue,
        }
        if !crate::utils::relay::is_public_relay_url(parsed.as_str()) {
            continue;
        }
        if crate::stores::relay::is_relay_blocked(parsed.as_str()) {
            continue;
        }
        let canonical = parsed.as_str().to_string();
        if !out.contains(&canonical) {
            out.push(canonical);
        }
    }
    out
}

/// Handle a parsed deep link: verify the order exists on validated public relays,
/// cache it locally, and either navigate directly (same daemon / read-only) or
/// queue an explicit confirmation modal before switching the active Mostro daemon.
///
/// Never mutates `MostroNodeConfig` or publishes NIP-78 sync silently.
pub async fn handle_mostro_deep_link(link: &ParsedSourceTag) -> Result<(), String> {
    let current = crate::stores::mostro::try_get_node_config();
    let daemon_pk_hex = link.mostro_pubkey.to_hex();
    let matches_current = current
        .as_ref()
        .map(|c| c.pubkey == daemon_pk_hex)
        .unwrap_or(false);

    let candidate_relays = if link.relays.is_empty() {
        current.as_ref().map(|c| c.relays.clone()).unwrap_or_default()
    } else {
        link.relays.clone()
    };
    let validated_relays = filter_valid_deeplink_relays(&candidate_relays);
    if validated_relays.is_empty() {
        return Err("Deep link did not provide any valid public relays".to_string());
    }

    let order_id_str = link.order_id.to_string();

    // Verify the order actually exists BEFORE prompting a daemon switch or navigating.
    // Cache the fetched event into `p2p_store` so `MostroOrderDetail` can render it
    // even when it only lives on the deep-linked daemon's relays.
    match verify_order_exists(&order_id_str, &daemon_pk_hex, &validated_relays).await {
        Ok(event) => {
            crate::stores::social::p2p_store::upsert_order_from_event(&event);
        }
        Err(_) => {
            crate::stores::mostro::enqueue_background_toast(
                "Deep link target not found".to_string(),
                format!(
                    "Order {} was not found on the daemon's relays. The link may be expired.",
                    order_id_str
                ),
            );
            return Ok(());
        }
    }

    let naddr = build_naddr(38383, &daemon_pk_hex, &order_id_str)
        .ok_or_else(|| "Failed to build naddr".to_string())?;

    if matches_current {
        crate::stores::mostro::deeplink::set_pending_deep_link(naddr);
        return Ok(());
    }

    // Unauthenticated users cannot persist a daemon switch; open the cached order
    // read-only and inform them.
    if !crate::stores::auth_store::is_authenticated() {
        crate::stores::mostro::enqueue_background_toast(
            "Sign in to switch Mostro daemons".to_string(),
            "Viewing order read-only. Sign in before switching your active Mostro daemon."
                .to_string(),
        );
        crate::stores::mostro::deeplink::set_pending_deep_link(naddr);
        return Ok(());
    }

    // Safety guard: block switching daemons when the user has active trades on the
    // current daemon.
    let active = crate::stores::mostro::trade_store::active_trades_for_daemon();
    let current_pk = current.as_ref().map(|c| c.pubkey.clone());
    if !active.is_empty()
        && current_pk
            .as_deref()
            .is_some_and(|pk| !pk.is_empty() && pk != daemon_pk_hex)
    {
        return Err(format!(
            "Cannot switch daemons: you have {} active trade(s) on the current daemon. Please complete or cancel them before switching.",
            active.len()
        ));
    }

    // Different daemon: require explicit user approval in a modal before calling
    // `node_config::save_config` (which also syncs via NIP-78).
    crate::stores::mostro::deeplink::set_pending_daemon_switch_prompt(
        crate::stores::mostro::deeplink::PendingDaemonSwitchPrompt {
            order_id: order_id_str,
            naddr,
            current_pubkey: current_pk,
            target_pubkey: daemon_pk_hex,
            target_relays: validated_relays,
        },
    );

    Ok(())
}

/// Try to fetch a kind 38383 order event by its d-tag (order UUID).
///
/// Connects validated public relays ephemerally via `connect_ephemeral_relays_guarded`
/// so querying an external daemon's relays does not fail with `relay_not_found_with_url`
/// or leak pool slots.
pub async fn verify_order_exists(
    order_id: &str,
    daemon_pubkey_hex: &str,
    relays: &[String],
) -> Result<Event, String> {
    let daemon_pk = PublicKey::from_hex(daemon_pubkey_hex)
        .map_err(|e| format!("Invalid daemon pubkey: {e}"))?;

    let validated = filter_valid_deeplink_relays(relays);
    if validated.is_empty() {
        return Err("No valid public relays available".to_string());
    }

    let filter = nostr::filter::Filter::new()
        .kind(nostr::event::Kind::Custom(38383))
        .author(daemon_pk)
        .identifier(order_id.to_string())
        .limit(1);

    let client = crate::stores::nostr_client::get_client()
        .ok_or("Nostr client not initialized")?;

    let eph =
        crate::stores::relay::coverage::connect_ephemeral_relays_guarded(&client, &validated).await;

    let targets: Vec<_> = eph
        .connected
        .iter()
        .filter_map(|u| nostr::types::url::RelayUrl::parse(u.as_str()).ok())
        .map(|u| (u, vec![filter.clone()]))
        .collect();

    if targets.is_empty() {
        return Err("Could not connect to any validated daemon relay".to_string());
    }

    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Targeted(targets),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Relay fetch failed: {e}"))?;

    events
        .into_iter()
        .filter(|e| e.verify().is_ok())
        .max_by_key(|e| e.created_at)
        .ok_or_else(|| "Order not found on relays within 10s".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_valid_deeplink_relays_blocks_ssrf_credentials_and_plaintext() {
        let input = vec![
            "wss://relay.damus.io".to_string(),
            "wss://relay.damus.io".to_string(), // duplicate
            "ws://relay.damus.io".to_string(),  // non-onion plaintext ws rejected
            "wss://127.0.0.1:8080".to_string(),
            "wss://169.254.169.254/latest".to_string(),
            "wss://10.0.0.5/relay".to_string(),
            "wss://user:pass@relay.damus.io".to_string(),
            "https://relay.damus.io".to_string(),
            "ws://example123456.onion".to_string(),
        ];
        let filtered = filter_valid_deeplink_relays(&input);
        assert_eq!(
            filtered,
            vec![
                "wss://relay.damus.io/".to_string(),
                "ws://example123456.onion/".to_string(),
            ]
        );
    }
}
