//! Relay-specific publishing
//!
//! Functions for publishing events to specific relays.
//! Note: With NIP-65 gossip routing, SDK handles relay selection automatically.
//! These functions are available for advanced use cases but not typically needed.
use super::fetching::get_client;
use super::signals::HAS_SIGNER;
use super::types::PublishResult;
use crate::stores::relay;
use dioxus::prelude::ReadableExt;
use futures::future::join_all;
use futures::stream::{FuturesUnordered, StreamExt};
use nostr_sdk::prelude::*;
/// Parse relay URLs with validation logging and deduplication
///
/// Returns validated, deduplicated URLs and logs warnings for any invalid URLs.
/// Returns an error if no valid URLs remain after filtering.
///
/// # Errors
/// Returns `Err` if all provided URLs are invalid.
fn parse_relay_urls(relay_urls: &[String]) -> Result<Vec<nostr::types::url::RelayUrl>, String> {
    use std::collections::HashSet;
    let (valid_urls, invalid_urls): (Vec<_>, Vec<_>) = relay_urls
        .iter()
        .map(|r| (r.clone(), nostr::types::url::RelayUrl::parse(r)))
        .partition(|(_, result)| result.is_ok());
    for (url, _) in &invalid_urls {
        log::warn!("Invalid relay URL skipped: {}", url);
    }
    let mut seen = HashSet::new();
    let urls: Vec<nostr::types::url::RelayUrl> = valid_urls
        .into_iter()
        .filter_map(|(_, r)| r.ok())
        .filter(|url| seen.insert(url.to_string()))
        .collect();
    if urls.is_empty() {
        return Err("No valid relay URLs provided".to_string());
    }
    Ok(urls)
}

/// Publish a NIP-62 vanish request (`kind 62`) directly to target relays and
/// await real per-relay `OK` / rejection feedback.
///
/// When `all_relays` is true, emits `VanishTarget::AllRelays` (`["relay", "ALL_RELAYS"]`)
/// per NIP-62 so every relay receiving the event treats it as a global vanish
/// request rather than a subset. Also records the vanish event in the local DB.
pub async fn publish_vanish_request_scoped(
    relay_urls: Vec<String>,
    all_relays: bool,
    reason: String,
) -> std::result::Result<PublishResult, String> {
    let client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }

    let urls = parse_relay_urls(&relay_urls)?
        .into_iter()
        .filter(|relay_url| !relay::is_relay_blocked(relay_url.as_str()))
        .collect::<Vec<_>>();
    if urls.is_empty() {
        return Err("No unblocked relay URLs provided".to_string());
    }

    let target = if all_relays {
        VanishTarget::AllRelays
    } else {
        VanishTarget::relays(urls.clone())
    };
    let builder = VanishRequest::new(target)
        .reason(reason.trim().to_string())
        .into_event_builder();
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign vanish request: {}", e))?;
    let event_id = event.id.to_hex();

    // Record locally first so native PolicyNdbDatabase / web SQLite suppresses
    // the vanished author's cached events immediately, and propagate through
    // event_cache so in-memory caches (`NOTES`, `VANISHED_AUTHORS`, `profiles`,
    // `feed_cache`) purge matching entries without waiting for a reload.
    let _ = client.database().save_event(&event).await;
    crate::stores::event_cache::enqueue_ingested_event(event.clone());

    // Ensure every target relay is temporarily connected via the refcounted
    // ephemeral write guard so non-pool relays are cleanly removed afterward.
    let url_strings: Vec<String> = urls.iter().map(ToString::to_string).collect();
    let eph_guard =
        crate::stores::relay::coverage::connect_ephemeral_relays_for_write_guarded(
            &client,
            &url_strings,
        )
        .await;

    let mut successful_relays = Vec::new();
    let mut failed_relays: Vec<(String, String)> = Vec::new();
    let connected_set: std::collections::HashSet<nostr::types::url::RelayUrl> = eph_guard
        .connected
        .iter()
        .filter_map(|s| nostr::types::url::RelayUrl::parse(s).ok())
        .collect();
    let mut connected_urls = Vec::with_capacity(urls.len());
    for url in urls {
        if connected_set.contains(&url) {
            connected_urls.push(url);
        } else {
            failed_relays.push((
                url.to_string(),
                "Could not connect to target relay".to_string(),
            ));
        }
    }
    if !connected_urls.is_empty() {
        #[allow(clippy::disallowed_methods)]
        // NIP-62 compliance check requires per-relay OK acknowledgment before wiping local state.
        // Event is already saved locally above; batch all target relays in one SDK call to avoid
        // N× duplicate Schnorr verification and database/gossip writes.
        match client
            .send_event(&event)
            .to(connected_urls.clone())
            .save_into_database(false)
            .await
        {
            Ok(output) => {
                for url in &connected_urls {
                    let url_str = url.to_string();
                    if output.success.contains_key(url) {
                        successful_relays.push(url_str);
                    } else if let Some(err) = output.failed.get(url) {
                        failed_relays.push((url_str, err.clone()));
                    } else {
                        failed_relays.push((url_str, "Relay did not acknowledge OK".to_string()));
                    }
                }
            }
            Err(e) => {
                let err_str = e.to_string();
                for url in &connected_urls {
                    failed_relays.push((url.to_string(), err_str.clone()));
                }
            }
        }
    }
    eph_guard.cleanup().await;

    log::info!(
        "Vanish request {} delivered: {}/{} relays acknowledged OK",
        event_id,
        successful_relays.len(),
        successful_relays.len() + failed_relays.len()
    );
    Ok(PublishResult {
        event_id,
        queued: false,
        successful_relays,
        failed_relays,
        event: Some(event),
    })
}
/// Whether sending `event` would re-broadcast another user's protected
/// event.
///
/// NIP-70: an event carrying a `-` tag may only be sent to the relays its
/// author chose, so a client must never re-send someone else's protected
/// event to relays of its own choosing. The author may re-send their own.
pub fn is_protected_rebroadcast(event: &nostr::event::Event, current_user_hex: Option<&str>) -> bool {
    event.is_protected()
        && !current_user_hex.is_some_and(|user| user.eq_ignore_ascii_case(&event.pubkey.to_hex()))
}

fn refuse_protected_rebroadcast(event: &nostr::event::Event) -> std::result::Result<(), String> {
    if is_protected_rebroadcast(event, current_user_hex().as_deref()) {
        log::warn!(
            "Refused to re-broadcast protected event {} from {} (NIP-70)",
            event.id,
            event.pubkey
        );
        return Err("This is a protected event (NIP-70): only its author can republish it.".to_string());
    }
    Ok(())
}

fn current_user_hex() -> Option<String> {
    let pubkey = crate::stores::auth_store::get_pubkey()?;
    crate::utils::nips::nip19::normalize_pubkey(&pubkey).ok()
}

/// Send a pre-signed event to specific relays
///
/// Takes an already-signed Event and sends it directly to the specified relays,
/// preserving the original cryptographic signature.
pub async fn send_presigned_event_to_relays(
    event: nostr::event::Event,
    relay_urls: Vec<String>,
) -> std::result::Result<PublishResult, String> {
    let _client = get_client().ok_or("Client not initialized")?;
    refuse_protected_rebroadcast(&event)?;
    let event_id = event.id.to_hex();
    let queue_id = crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("broadcast".to_string()),
        Some(relay_urls),
        std::collections::HashMap::new(),
    ).await;
    let result = PublishResult::queued(queue_id, event_id);
    log::info!("Pre-signed event queued: {}", result.event_id);
    Ok(result)
}

/// Canonicalize, deduplicate, and filter target relay URLs for outbound sends
/// and live subscriptions, honoring `active_e2e_relay()`, `ws://` → `wss://`
/// upgrades, public-host / credential / `.onion` proxy gating via
/// [`crate::stores::relay::coverage::is_connectable_public_relay_url`], and
/// user-blocked relays.
pub fn resolve_effective_relay_urls(raw_urls: &[String]) -> Vec<nostr::types::url::RelayUrl> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        return nostr::types::url::RelayUrl::parse(&e2e_url)
            .into_iter()
            .collect();
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for raw in raw_urls {
        let upgraded = crate::utils::relay::upgrade_to_secure_relay_url(raw);
        if !crate::stores::relay::coverage::is_connectable_public_relay_url(&upgraded) {
            log::warn!("Unconnectable or non-public relay URL skipped: {}", raw);
            continue;
        }
        let Ok(url) = nostr::types::url::RelayUrl::parse(&upgraded) else {
            log::warn!("Invalid relay URL skipped: {}", raw);
            continue;
        };
        if relay::is_relay_blocked(url.as_str()) {
            continue;
        }
        if seen.insert(url.clone()) {
            out.push(url);
        }
    }
    out
}

/// Send a pre-signed event directly to specific relays and await per-relay
/// `OK` / rejection acknowledgments.
///
/// Used where the caller MUST confirm at least one relay accepted an event
/// before advancing irreversible local state (e.g. MLS publish-before-apply
/// commits in `marmot_store`).
pub async fn send_presigned_event_confirmed(
    event: nostr::event::Event,
    relay_urls: Vec<String>,
) -> std::result::Result<PublishResult, String> {
    let client = get_client().ok_or("Client not initialized")?;
    refuse_protected_rebroadcast(&event)?;
    let urls = resolve_effective_relay_urls(&relay_urls);
    if urls.is_empty() {
        return Err("No unblocked target relay URLs provided".to_string());
    }
    let event_id = event.id.to_hex();
    let url_strings: Vec<String> = urls.iter().map(ToString::to_string).collect();
    let eph_guard =
        crate::stores::relay::coverage::connect_ephemeral_relays_for_write_guarded(
            &client,
            &url_strings,
        )
        .await;

    let mut successful_relays = Vec::new();
    let mut failed_relays: Vec<(String, String)> = Vec::new();
    let connected_set: std::collections::HashSet<nostr::types::url::RelayUrl> = eph_guard
        .connected
        .iter()
        .filter_map(|s| nostr::types::url::RelayUrl::parse(s).ok())
        .collect();
    let mut connected_urls = Vec::with_capacity(urls.len());
    for url in urls {
        if connected_set.contains(&url) {
            connected_urls.push(url);
        } else {
            failed_relays.push((
                url.to_string(),
                "Could not connect to target relay".to_string(),
            ));
        }
    }
    if !connected_urls.is_empty() {
        #[allow(clippy::disallowed_methods)]
        // Publish-before-apply MLS commits require real per-relay OK confirmation before merging
        // epoch state. Send in one batch with `save_into_database(false)` so relay-rejected events
        // are never persisted locally and Schnorr verification runs once.
        match client
            .send_event(&event)
            .to(connected_urls.clone())
            .save_into_database(false)
            .await
        {
            Ok(output) => {
                for url in &connected_urls {
                    let url_str = url.to_string();
                    if output.success.contains_key(url) {
                        successful_relays.push(url_str);
                    } else if let Some(err) = output.failed.get(url) {
                        failed_relays.push((url_str, err.clone()));
                    } else {
                        failed_relays.push((url_str, "Relay did not acknowledge OK".to_string()));
                    }
                }
            }
            Err(e) => {
                let err_str = e.to_string();
                for url in &connected_urls {
                    failed_relays.push((url.to_string(), err_str.clone()));
                }
            }
        }
    }
    eph_guard.cleanup().await;

    if !successful_relays.is_empty() {
        let _ = client.database().save_event(&event).await;
    }

    Ok(PublishResult {
        event_id,
        queued: false,
        successful_relays,
        failed_relays,
        event: Some(event),
    })
}

/// Send a pre-signed event directly to specific relays and await per-relay
/// `OK` / rejection acknowledgments with a strict per-relay timeout.
///
/// Used for freshness-gated protocol commands (e.g. Mostro v2 kind-14 DMs,
/// which the daemon rejects after 10 seconds) where queuing or waiting on a
/// dead secondary relay would expire `created_at` before delivery.
pub async fn send_presigned_event_confirmed_with_timeout(
    event: nostr::event::Event,
    relay_urls: Vec<String>,
    per_relay_timeout: std::time::Duration,
) -> std::result::Result<PublishResult, String> {
    let client = get_client().ok_or("Client not initialized")?;
    refuse_protected_rebroadcast(&event)?;
    let urls: Vec<nostr::types::url::RelayUrl> = parse_relay_urls(&relay_urls)?
        .into_iter()
        .filter(|relay_url| !relay::is_relay_blocked(relay_url.as_str()))
        .collect();
    if urls.is_empty() {
        return Err("No unblocked target relay URLs provided".to_string());
    }
    let event_id = event.id.to_hex();
    let url_strings: Vec<String> = urls.iter().map(ToString::to_string).collect();
    let eph_guard =
        crate::stores::relay::coverage::connect_ephemeral_relays_for_write_guarded(
            &client,
            &url_strings,
        )
        .await;

    let mut successful_relays = Vec::new();
    let mut failed_relays: Vec<(String, String)> = Vec::new();
    let connected_set: std::collections::HashSet<nostr::types::url::RelayUrl> = eph_guard
        .connected
        .iter()
        .filter_map(|s| nostr::types::url::RelayUrl::parse(s).ok())
        .collect();
    let mut connected_urls = Vec::with_capacity(urls.len());
    for url in urls {
        if connected_set.contains(&url) {
            connected_urls.push(url);
        } else {
            failed_relays.push((
                url.to_string(),
                "Could not connect to target relay".to_string(),
            ));
        }
    }
    if !connected_urls.is_empty() {
        #[allow(clippy::disallowed_methods)]
        // Freshness-gated protocol commands require immediate per-relay OK confirmation within
        // `per_relay_timeout`; batch all connected relays with `save_into_database(false)` so
        // rejected events are never persisted locally.
        match client
            .send_event(&event)
            .to(connected_urls.clone())
            .save_into_database(false)
            .ok_timeout(per_relay_timeout)
            .await
        {
            Ok(output) => {
                for url in &connected_urls {
                    let url_str = url.to_string();
                    if output.success.contains_key(url) {
                        successful_relays.push(url_str);
                    } else if let Some(err) = output.failed.get(url) {
                        failed_relays.push((url_str, err.clone()));
                    } else {
                        failed_relays.push((url_str, "Relay did not acknowledge OK".to_string()));
                    }
                }
            }
            Err(e) => {
                let err_str = e.to_string();
                for url in &connected_urls {
                    failed_relays.push((url.to_string(), err_str.clone()));
                }
            }
        }
    }
    eph_guard.cleanup().await;

    if !successful_relays.is_empty() {
        let _ = client.database().save_event(&event).await;
    }

    Ok(PublishResult {
        event_id,
        queued: false,
        successful_relays,
        failed_relays,
        event: Some(event),
    })
}

/// Typed per-relay outcome returned by [`send_presigned_event_confirmed_classified`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayDeliveryOutcome {
    /// Relay returned `OK true` (or `OK false` with NIP-01 `duplicate:` prefix).
    Accepted,
    /// Relay deterministically returned `OK false` (excluding `duplicate:`) or
    /// auth rejection.
    Rejected {
        reason: String,
        required_pow: Option<u8>,
    },
    /// Failed before any wire frame could be written (relay missing from pool,
    /// write capability disabled, not connected prior to send, or
    /// `ErrorKind::Unsupported`). Safe to treat as unexposed for rollback.
    UnexposedFailed { reason: String },
    /// Transport/timeout/disconnect/IO/non-ack error after pre-send checks
    /// passed (`CompletionUnknown`). Bytes may have reached the relay — callers
    /// MUST NOT assume rejection or roll back local state.
    PossiblyExposed { reason: String },
}

/// Aggregated typed outcome across all target relays for one pre-signed event.
#[derive(Clone, Debug)]
pub struct ClassifiedPublishResult {
    pub event_id: String,
    pub per_relay: Vec<(String, RelayDeliveryOutcome)>,
}

impl ClassifiedPublishResult {
    pub fn any_accepted(&self) -> bool {
        self.per_relay
            .iter()
            .any(|(_, o)| matches!(o, RelayDeliveryOutcome::Accepted))
    }

    pub fn all_deterministically_rejected(&self) -> bool {
        !self.per_relay.is_empty()
            && self
                .per_relay
                .iter()
                .all(|(_, o)| matches!(o, RelayDeliveryOutcome::Rejected { .. }))
    }

    /// True when every target relay either rejected the event deterministically
    /// or failed locally before any bytes could be written to the socket.
    /// Rollback is ONLY sound when this returns `true`.
    pub fn all_unexposed_failed_or_rejected(&self) -> bool {
        !self.per_relay.is_empty()
            && self.per_relay.iter().all(|(_, o)| {
                matches!(
                    o,
                    RelayDeliveryOutcome::Rejected { .. }
                        | RelayDeliveryOutcome::UnexposedFailed { .. }
                )
            })
    }

    /// True when at least one relay may have received the event bytes even
    /// though no `OK true` was observed (`CompletionUnknown`).
    pub fn any_possibly_exposed(&self) -> bool {
        self.per_relay
            .iter()
            .any(|(_, o)| matches!(o, RelayDeliveryOutcome::PossiblyExposed { .. }))
    }

    pub fn any_ambiguous(&self) -> bool {
        self.any_possibly_exposed()
    }

    pub fn accepted_relays(&self) -> Vec<String> {
        self.per_relay
            .iter()
            .filter(|(_, o)| matches!(o, RelayDeliveryOutcome::Accepted))
            .map(|(url, _)| url.clone())
            .collect()
    }

    pub fn rejected_relays(&self) -> Vec<(String, String, Option<u8>)> {
        self.per_relay
            .iter()
            .filter_map(|(url, o)| match o {
                RelayDeliveryOutcome::Rejected {
                    reason,
                    required_pow,
                } => Some((url.clone(), reason.clone(), *required_pow)),
                _ => None,
            })
            .collect()
    }

    pub fn ambiguous_relays(&self) -> Vec<(String, String)> {
        self.per_relay
            .iter()
            .filter_map(|(url, o)| match o {
                RelayDeliveryOutcome::PossiblyExposed { reason } => {
                    Some((url.clone(), reason.clone()))
                }
                _ => None,
            })
            .collect()
    }

    pub fn max_required_pow(&self) -> Option<u8> {
        self.per_relay
            .iter()
            .filter_map(|(_, o)| match o {
                RelayDeliveryOutcome::Rejected { required_pow, .. } => *required_pow,
                _ => None,
            })
            .max()
    }

    pub fn has_pow_rejection(&self) -> bool {
        self.per_relay.iter().any(|(_, o)| match o {
            RelayDeliveryOutcome::Rejected {
                reason,
                required_pow,
            } => required_pow.is_some() || relay::refusal::is_pow_rejection_message(reason),
            _ => false,
        })
    }

    pub fn summary_error(&self) -> String {
        let mut parts = Vec::new();
        for (url, outcome) in &self.per_relay {
            match outcome {
                RelayDeliveryOutcome::Accepted => {}
                RelayDeliveryOutcome::Rejected { reason, .. } => {
                    parts.push(format!("{url}: rejected ({reason})"));
                }
                RelayDeliveryOutcome::UnexposedFailed { reason } => {
                    parts.push(format!("{url}: unreachable ({reason})"));
                }
                RelayDeliveryOutcome::PossiblyExposed { reason } => {
                    parts.push(format!("{url}: delivery uncertain ({reason})"));
                }
            }
        }
        if parts.is_empty() {
            "No target relays accepted the event".to_string()
        } else {
            parts.join("; ")
        }
    }
}

/// Send a pre-signed event directly to specific relays using per-relay
/// `Relay::send_event().wait_for_ok(true)` so `nostr_sdk::error::ErrorKind` is
/// preserved without string flattening:
/// - `Ok(out)` with `out.status.is_ack()` or `duplicate:` rejection → [`RelayDeliveryOutcome::Accepted`]
/// - `Err(err)` with `ErrorKind::Rejected` (non-duplicate) → [`RelayDeliveryOutcome::Rejected`]
/// - Pre-send missing/disconnected/non-writable check or `ErrorKind::Unsupported` → [`RelayDeliveryOutcome::UnexposedFailed`]
/// - Post-send Timeout/State/IO/Transport/disconnect/non-ack → [`RelayDeliveryOutcome::PossiblyExposed`]
///
/// Canonicalizes URLs via [`resolve_effective_relay_urls`], verifies BIP-340
/// event ID/signature before sending, feeds refusal hints (including `pow:`
/// requirements) into `relay::refusal`, and keeps session-persistent group
/// relays connected when `keep_connected` is true.
pub async fn send_presigned_event_confirmed_classified(
    event: nostr::event::Event,
    relay_urls: Vec<String>,
    ok_timeout: std::time::Duration,
    auth_timeout: std::time::Duration,
    keep_connected: bool,
) -> std::result::Result<ClassifiedPublishResult, String> {
    let client = get_client().ok_or("Client not initialized")?;
    refuse_protected_rebroadcast(&event)?;
    event
        .verify()
        .map_err(|e| format!("Refusing to publish invalid event signature/ID: {e}"))?;
    let urls = resolve_effective_relay_urls(&relay_urls);
    if urls.is_empty() {
        return Err("No unblocked target relay URLs provided".to_string());
    }
    let event_id = event.id.to_hex();
    let url_strings: Vec<String> = urls.iter().map(ToString::to_string).collect();

    // Establish connections once across the target set: keep session-persistent
    // `GOSSIP` relays alive for MLS group traffic, or use refcounted ephemeral
    // guards for one-shot inbox/KeyPackage deliveries.
    let (_persistent_grants, ephemeral_guard) = if keep_connected {
        let connected =
            crate::stores::relay::coverage::ensure_gossip_relays_connected(&client, &url_strings)
                .await;
        let conn_strs: Vec<String> = connected.iter().map(ToString::to_string).collect();
        let grants =
            crate::stores::relay::coverage::acquire_temporary_write_grants(&client, &conn_strs)
                .await;
        (Some(grants), None)
    } else {
        let eph = crate::stores::relay::coverage::connect_ephemeral_relays_for_write_guarded(
            &client,
            &url_strings,
        )
        .await;
        (None, Some(eph))
    };

    let pool_relays = client.relays().all().await;
    let mut futs = Vec::with_capacity(urls.len());
    for url in urls {
        let url_str = url.to_string();
        let relay_handle = pool_relays.get(&url).cloned();
        let ev_clone = event.clone();
        futs.push(async move {
            let Some(relay_handle) = relay_handle else {
                return (
                    url_str,
                    RelayDeliveryOutcome::UnexposedFailed {
                        reason: "Could not connect to target relay".to_string(),
                    },
                );
            };
            // Check write capability and socket connectedness *before* calling
            // `send_event`: in nostr-sdk 0.45, a socket disconnect *after*
            // writing frames also returns `Error::not_connected()` (`ErrorKind::State`),
            // so any `ErrorKind::State` from `send_event` itself MUST be
            // treated as `PossiblyExposed`.
            if !relay_handle.capabilities().can_write() {
                return (
                    url_str,
                    RelayDeliveryOutcome::UnexposedFailed {
                        reason: "Relay write actions are disabled".to_string(),
                    },
                );
            }
            if !relay_handle.status().is_connected() {
                return (
                    url_str,
                    RelayDeliveryOutcome::UnexposedFailed {
                        reason: format!("Relay not connected ({:?})", relay_handle.status()),
                    },
                );
            }
            #[allow(clippy::disallowed_methods)]
            // Classified publish-before-apply / Welcome PoW delivery requires typed `Relay::send_event` ErrorKind preservation.
            let res = relay_handle
                .send_event(&ev_clone)
                .wait_for_ok(true)
                .ok_timeout(ok_timeout)
                .authentication_timeout(auth_timeout)
                .await;
            let outcome = match res {
                Ok(out) => {
                    if out.status().is_ack() {
                        RelayDeliveryOutcome::Accepted
                    } else {
                        RelayDeliveryOutcome::PossiblyExposed {
                            reason: "Relay did not return OK ack".to_string(),
                        }
                    }
                }
                Err(err) => {
                    let reason = err.to_string();
                    crate::stores::relay::refusal::record_learned_hint_from_message(&url, &reason);
                    match err.kind() {
                        nostr_sdk::error::ErrorKind::Rejected => {
                            if matches!(
                                nostr::message::relay::MachineReadablePrefix::parse(&reason),
                                Some(nostr::message::relay::MachineReadablePrefix::Duplicate)
                            ) {
                                RelayDeliveryOutcome::Accepted
                            } else {
                                let required_pow =
                                    crate::stores::relay::refusal::parse_pow_difficulty_from_message(
                                        &reason,
                                    );
                                RelayDeliveryOutcome::Rejected {
                                    reason,
                                    required_pow,
                                }
                            }
                        }
                        nostr_sdk::error::ErrorKind::Unsupported => {
                            RelayDeliveryOutcome::UnexposedFailed { reason }
                        }
                        _ => RelayDeliveryOutcome::PossiblyExposed { reason },
                    }
                }
            };
            (url_str, outcome)
        });
    }

    let per_relay = join_all(futs).await;
    if let Some(eph) = ephemeral_guard {
        eph.cleanup().await;
    }

    Ok(ClassifiedPublishResult {
        event_id,
        per_relay,
    })
}

/// Outcome of [`send_presigned_event_until_acks`]: caller-visible confirmation
/// returns as soon as `required_acks` relays accept, while any remaining
/// in-flight inbox relays complete asynchronously on `tail_rx`.
pub struct WavePublishResult {
    pub initial: ClassifiedPublishResult,
    pub tail_rx: Option<tokio::sync::oneshot::Receiver<ClassifiedPublishResult>>,
}

/// Send a pre-signed event independently to each target relay via
/// `FuturesUnordered` (`Relay::send_event().wait_for_ok(true)`), returning
/// immediately once `required_acks` relays confirm acceptance and allowing
/// remaining slower/unreachable relays to settle in a bounded background tail
/// pass (`welcome_relays.rs` wave semantics).
pub async fn send_presigned_event_until_acks(
    event: nostr::event::Event,
    relay_urls: Vec<String>,
    required_acks: usize,
    ok_timeout: std::time::Duration,
    auth_timeout: std::time::Duration,
    keep_connected: bool,
) -> std::result::Result<WavePublishResult, String> {
    let client = get_client().ok_or("Client not initialized")?;
    refuse_protected_rebroadcast(&event)?;
    event
        .verify()
        .map_err(|e| format!("Refusing to publish invalid event signature/ID: {e}"))?;
    let urls = resolve_effective_relay_urls(&relay_urls);
    if urls.is_empty() {
        return Err("No unblocked target relay URLs provided".to_string());
    }
    let event_id = event.id.to_hex();
    let url_strings: Vec<String> = urls.iter().map(ToString::to_string).collect();
    let target_acks = required_acks.max(1).min(urls.len());

    let (persistent_grants, ephemeral_guard) = if keep_connected {
        let connected =
            crate::stores::relay::coverage::ensure_gossip_relays_connected(&client, &url_strings)
                .await;
        let conn_strs: Vec<String> = connected.iter().map(ToString::to_string).collect();
        let grants =
            crate::stores::relay::coverage::acquire_temporary_write_grants(&client, &conn_strs)
                .await;
        (Some(grants), None)
    } else {
        let eph = crate::stores::relay::coverage::connect_ephemeral_relays_for_write_guarded(
            &client,
            &url_strings,
        )
        .await;
        (None, Some(eph))
    };

    let pool_relays = client.relays().all().await;
    let mut futs = FuturesUnordered::new();
    for url in urls {
        let url_str = url.to_string();
        let relay_handle = pool_relays.get(&url).cloned();
        let ev_clone = event.clone();
        futs.push(async move {
            let Some(relay_handle) = relay_handle else {
                return (
                    url_str,
                    RelayDeliveryOutcome::UnexposedFailed {
                        reason: "Could not connect to target relay".to_string(),
                    },
                );
            };
            if !relay_handle.capabilities().can_write() {
                return (
                    url_str,
                    RelayDeliveryOutcome::UnexposedFailed {
                        reason: "Relay write actions are disabled".to_string(),
                    },
                );
            }
            if !relay_handle.status().is_connected() {
                return (
                    url_str,
                    RelayDeliveryOutcome::UnexposedFailed {
                        reason: format!("Relay not connected ({:?})", relay_handle.status()),
                    },
                );
            }
            #[allow(clippy::disallowed_methods)]
            // Per-relay independent Welcome wave publish requires typed `Relay::send_event` ErrorKind preservation.
            let res = relay_handle
                .send_event(&ev_clone)
                .wait_for_ok(true)
                .ok_timeout(ok_timeout)
                .authentication_timeout(auth_timeout)
                .await;
            let outcome = match res {
                Ok(out) => {
                    if out.status().is_ack() {
                        RelayDeliveryOutcome::Accepted
                    } else {
                        RelayDeliveryOutcome::PossiblyExposed {
                            reason: "Relay did not return OK ack".to_string(),
                        }
                    }
                }
                Err(err) => {
                    let reason = err.to_string();
                    crate::stores::relay::refusal::record_learned_hint_from_message(&url, &reason);
                    match err.kind() {
                        nostr_sdk::error::ErrorKind::Rejected => {
                            if matches!(
                                nostr::message::relay::MachineReadablePrefix::parse(&reason),
                                Some(nostr::message::relay::MachineReadablePrefix::Duplicate)
                            ) {
                                RelayDeliveryOutcome::Accepted
                            } else {
                                let required_pow =
                                    crate::stores::relay::refusal::parse_pow_difficulty_from_message(
                                        &reason,
                                    );
                                RelayDeliveryOutcome::Rejected {
                                    reason,
                                    required_pow,
                                }
                            }
                        }
                        nostr_sdk::error::ErrorKind::Unsupported => {
                            RelayDeliveryOutcome::UnexposedFailed { reason }
                        }
                        _ => RelayDeliveryOutcome::PossiblyExposed { reason },
                    }
                }
            };
            (url_str, outcome)
        });
    }

    let mut per_relay: Vec<(String, RelayDeliveryOutcome)> = Vec::new();
    let mut accepted_count = 0usize;
    while let Some(item) = futs.next().await {
        if matches!(item.1, RelayDeliveryOutcome::Accepted) {
            accepted_count += 1;
        }
        per_relay.push(item);
        if accepted_count >= target_acks && !futs.is_empty() {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let tail_event_id = event_id.clone();
            crate::platform::spawn::spawn_forever_catch_unwind(
                "relay_publish_wave_tail",
                async move {
                    let _keep_grants = persistent_grants;
                    let mut tail_per_relay = Vec::new();
                    while let Some(tail_item) = futs.next().await {
                        tail_per_relay.push(tail_item);
                    }
                    if let Some(eph) = ephemeral_guard {
                        eph.cleanup().await;
                    }
                    let _ = tx.send(ClassifiedPublishResult {
                        event_id: tail_event_id,
                        per_relay: tail_per_relay,
                    });
                },
            );
            return Ok(WavePublishResult {
                initial: ClassifiedPublishResult {
                    event_id,
                    per_relay,
                },
                tail_rx: Some(rx),
            });
        }
    }

    drop(persistent_grants);
    if let Some(eph) = ephemeral_guard {
        eph.cleanup().await;
    }

    Ok(WavePublishResult {
        initial: ClassifiedPublishResult {
            event_id,
            per_relay,
        },
        tail_rx: None,
    })
}

/// Broadcast an existing signed event to additional relays.
pub async fn broadcast_presigned_event(
    event: nostr::event::Event,
    relay_urls: Vec<String>,
) -> std::result::Result<PublishResult, String> {
    send_presigned_event_to_relays(event, relay_urls).await
}

#[cfg(test)]
mod protected_rebroadcast_tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    fn event(protected: bool) -> nostr::event::Event {
        let keys = nostr::key::Keys::generate();
        let mut tags: Vec<nostr::event::Tag> = Vec::new();
        if protected {
            tags.push(nostr::event::Tag::parse(["-"]).unwrap());
        }
        nostr::event::EventBuilder::new(nostr::event::Kind::TextNote, "note")
            .tags(tags)
            .finalize(&keys)
            .unwrap()
    }

    #[test]
    fn another_users_protected_event_is_never_rebroadcast() {
        let protected = event(true);
        assert!(protected.is_protected());
        assert!(is_protected_rebroadcast(&protected, Some(&"00".repeat(32))));
        assert!(is_protected_rebroadcast(&protected, None));
        // The author may re-send their own protected event (hex case-insensitive).
        let author = protected.pubkey.to_hex();
        assert!(!is_protected_rebroadcast(&protected, Some(&author)));
        assert!(!is_protected_rebroadcast(&protected, Some(&author.to_uppercase())));
    }

    #[test]
    fn unprotected_events_may_be_rebroadcast_by_anyone() {
        let open = event(false);
        assert!(!is_protected_rebroadcast(&open, Some(&"00".repeat(32))));
        assert!(!is_protected_rebroadcast(&open, None));
    }

    #[test]
    fn classified_publish_result_separates_unexposed_from_possibly_exposed() {
        let unexposed_only = ClassifiedPublishResult {
            event_id: "aa".repeat(32),
            per_relay: vec![
                (
                    "wss://r1.example".to_string(),
                    RelayDeliveryOutcome::Rejected {
                        reason: "blocked: no".to_string(),
                        required_pow: None,
                    },
                ),
                (
                    "wss://r2.example".to_string(),
                    RelayDeliveryOutcome::UnexposedFailed {
                        reason: "Relay not connected".to_string(),
                    },
                ),
            ],
        };
        assert!(!unexposed_only.any_accepted());
        assert!(!unexposed_only.any_possibly_exposed());
        assert!(unexposed_only.all_unexposed_failed_or_rejected());

        let with_exposed = ClassifiedPublishResult {
            event_id: "bb".repeat(32),
            per_relay: vec![
                (
                    "wss://r1.example".to_string(),
                    RelayDeliveryOutcome::UnexposedFailed {
                        reason: "Relay not connected".to_string(),
                    },
                ),
                (
                    "wss://r2.example".to_string(),
                    RelayDeliveryOutcome::PossiblyExposed {
                        reason: "timeout".to_string(),
                    },
                ),
            ],
        };
        assert!(!with_exposed.any_accepted());
        assert!(with_exposed.any_possibly_exposed());
        assert!(!with_exposed.all_unexposed_failed_or_rejected());
    }

    #[test]
    fn resolve_effective_relay_urls_rejects_private_hosts_credentials_and_unproxied_onion() {
        let urls = resolve_effective_relay_urls(&[
            "wss://relay.example.com".to_string(),
            "wss://127.0.0.1:7777".to_string(),
            "wss://192.168.1.10/ws".to_string(),
            "wss://user:secret@relay.example.com".to_string(),
            "ws://example1234567890.onion".to_string(),
            "wss://relay.example.org/notes/.onion/feed".to_string(),
        ]);
        let strs: Vec<String> = urls.iter().map(ToString::to_string).collect();
        assert_eq!(
            strs,
            vec![
                "wss://relay.example.com".to_string(),
                "wss://relay.example.org/notes/.onion/feed".to_string(),
            ]
        );
    }
}
