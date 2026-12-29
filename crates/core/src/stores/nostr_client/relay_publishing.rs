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
    let mut futs = Vec::with_capacity(urls.len());
    for url in urls {
        let client_clone = client.clone();
        let ev_clone = event.clone();
        futs.push(async move {
            let url_str = url.to_string();
            #[allow(clippy::disallowed_methods)]
            // NIP-62 compliance check requires per-relay OK acknowledgment before wiping local state.
            match client_clone
                .send_event(&ev_clone)
                .to([url.clone()])
                .await
            {
                Ok(output) => {
                    if output.success.contains_key(&url) {
                        (url_str, Ok(()))
                    } else if let Some(err) = output.failed.get(&url) {
                        (url_str, Err(err.clone()))
                    } else {
                        (url_str, Err("Relay did not acknowledge OK".to_string()))
                    }
                }
                Err(e) => (url_str, Err(e.to_string())),
            }
        });
    }
    for (url_str, res) in join_all(futs).await {
        match res {
            Ok(()) => successful_relays.push(url_str),
            Err(e) => failed_relays.push((url_str, e)),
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
    let urls = parse_relay_urls(&relay_urls)?;
    let event_id = event.id.to_hex();

    let mut successful_relays = Vec::new();
    let mut failed_relays: Vec<(String, String)> = Vec::new();
    let mut futs = Vec::with_capacity(urls.len());
    for url in urls {
        let client_clone = client.clone();
        let ev_clone = event.clone();
        futs.push(async move {
            let url_str = url.to_string();
            let eph = crate::stores::relay::coverage::connect_ephemeral_relays_for_write_guarded(
                &client_clone,
                std::slice::from_ref(&url_str),
            )
            .await;
            if eph.connected.is_empty() {
                eph.cleanup().await;
                return (url_str, Err("Could not connect to target relay".to_string()));
            }
            #[allow(clippy::disallowed_methods)]
            // Publish-before-apply MLS commits require real per-relay OK confirmation before merging epoch state.
            let res = match client_clone
                .send_event(&ev_clone)
                .to([url.clone()])
                .await
            {
                Ok(output) => {
                    if output.success.contains_key(&url) {
                        (url_str, Ok(()))
                    } else if let Some(err) = output.failed.get(&url) {
                        (url_str, Err(err.clone()))
                    } else {
                        (url_str, Err("Relay did not acknowledge OK".to_string()))
                    }
                }
                Err(e) => (url_str, Err(e.to_string())),
            };
            eph.cleanup().await;
            res
        });
    }
    for (url_str, res) in join_all(futs).await {
        match res {
            Ok(()) => successful_relays.push(url_str),
            Err(e) => failed_relays.push((url_str, e)),
        }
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
    use futures::future::{select, Either};
    use futures::pin_mut;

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

    let mut successful_relays = Vec::new();
    let mut failed_relays: Vec<(String, String)> = Vec::new();
    let mut futs = Vec::with_capacity(urls.len());
    for url in urls {
        let client_clone = client.clone();
        let ev_clone = event.clone();
        futs.push(async move {
            let url_str = url.to_string();
            let eph = crate::stores::relay::coverage::connect_ephemeral_relays_for_write_guarded(
                &client_clone,
                std::slice::from_ref(&url_str),
            )
            .await;
            if eph.connected.is_empty() {
                eph.cleanup().await;
                return (url_str, Err("Could not connect to target relay".to_string()));
            }
            let send_fut = async {
                #[allow(clippy::disallowed_methods)]
                // Freshness-gated protocol commands require immediate per-relay OK confirmation.
                client_clone.send_event(&ev_clone).to([url.clone()]).await
            };
            let timeout_fut = crate::platform::timer::sleep(per_relay_timeout);
            pin_mut!(send_fut, timeout_fut);
            let res = match select(send_fut, timeout_fut).await {
                Either::Left((Ok(output), _)) => {
                    if output.success.contains_key(&url) {
                        (url_str, Ok(()))
                    } else if let Some(err) = output.failed.get(&url) {
                        (url_str, Err(err.clone()))
                    } else {
                        (url_str, Err("Relay did not acknowledge OK".to_string()))
                    }
                }
                Either::Left((Err(e), _)) => (url_str, Err(e.to_string())),
                Either::Right((_, _)) => (
                    url_str,
                    Err(format!(
                        "Timed out waiting for relay OK ({}s)",
                        per_relay_timeout.as_secs()
                    )),
                ),
            };
            eph.cleanup().await;
            res
        });
    }
    for (url_str, res) in join_all(futs).await {
        match res {
            Ok(()) => successful_relays.push(url_str),
            Err(e) => failed_relays.push((url_str, e)),
        }
    }

    Ok(PublishResult {
        event_id,
        queued: false,
        successful_relays,
        failed_relays,
        event: Some(event),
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
}
