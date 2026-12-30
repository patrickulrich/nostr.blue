use dioxus::prelude::ReadableExt;
use mostro_core::prelude::*;
use nostr::prelude::*;
use nostr_sdk::prelude::Kind as NostrKind;

/// Safe automatic NIP-13 PoW ceiling so a misconfigured or hostile daemon
/// cannot hang the browser tab or grind past `mostro`'s 10-second freshness window.
#[cfg(target_arch = "wasm32")]
pub const AUTO_POW_CEILING: u8 = 16;

#[cfg(not(target_arch = "wasm32"))]
pub const AUTO_POW_CEILING: u8 = 20;

/// Pure guard: reject PoW difficulties that exceed the safe client ceiling.
pub fn validate_pow_ceiling(pow: u8) -> Result<(), String> {
    if pow > AUTO_POW_CEILING {
        return Err(format!(
            "Daemon requires NIP-13 PoW difficulty {pow}, which exceeds the safe client ceiling ({AUTO_POW_CEILING}). Switch to another daemon or lower PoW on the node."
        ));
    }
    Ok(())
}

/// Per-relay confirmation timeout for Mostro v2 protocol commands.
/// Kept well below the daemon's 10-second `FRESHNESS_SECS` window so dead
/// secondary relays cannot stall delivery past the freshness cutoff.
const DIRECT_SEND_RELAY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Maximum acceptable signing/PoW duration before transmission (seconds).
/// `mostrod` drops kind-14 events whose `created_at` is more than 10 seconds old.
const MAX_WRAP_FRESHNESS_SECS: u64 = 9;

/// True when a relay rejection looks permanent (policy/PoW/auth/rate-limit)
/// rather than a transient socket drop worth one fast re-wrap retry.
fn is_permanent_relay_rejection(failed_relays: &[(String, String)]) -> bool {
    failed_relays.iter().any(|(_, reason)| {
        let lower = reason.to_ascii_lowercase();
        lower.contains("pow:")
            || lower.contains("difficulty")
            || lower.contains("restricted:")
            || lower.contains("blocked:")
            || lower.contains("auth-required")
            || lower.contains("invalid:")
            || lower.contains("rate-limited")
    })
}

fn format_relay_failures(failed_relays: &[(String, String)]) -> String {
    if failed_relays.is_empty() {
        return "no target relays responded".to_string();
    }
    failed_relays
        .iter()
        .take(3)
        .map(|(url, err)| format!("{url}: {err}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Send a Mostro `Message` directly to a daemon over protocol v2 (NIP-44
/// direct, kind 14) with real per-relay `OK` confirmation.
///
/// Connects target relays **before** signing/PoW mining so `created_at` stays
/// inside `mostrod`'s 10-second freshness window (`FRESHNESS_SECS`), never
/// queues stale pre-signed events in `publish_queue`, and surfaces relay
/// rejections immediately so callers can roll back speculative state.
pub async fn send_mostro_message(
    message: &Message,
    identity_keys: &nostr::key::Keys,
    trade_keys: &nostr::key::Keys,
    node_pubkey: PublicKey,
    node_relays: &[String],
    pow: u8,
) -> Result<(), String> {
    if dioxus::core::Runtime::try_current().is_some()
        && !*crate::stores::ui::online_status::ONLINE_STATUS.peek()
    {
        return Err(
            "You are offline — reconnect before sending a Mostro trade command.".to_string(),
        );
    }

    let action = &message.get_inner_message_kind().action;
    let trade_pk_hex = trade_keys.public_key().to_hex();
    let target_cfg = super::super::node_config::try_get()
        .filter(|cfg| matches_pubkey(&cfg.pubkey, &node_pubkey))
        .or_else(|| {
            if dioxus::core::Runtime::try_current().is_some() {
                use crate::stores::entity_store::EntityStoreExt;
                let key = node_pubkey.to_hex().to_ascii_lowercase();
                super::super::node_config::KNOWN_DAEMONS
                    .resolve()
                    .peek_entry(&key)
            } else {
                None
            }
        });
    let (transport, effective_pow) = match target_cfg {
        Some(cfg) => {
            if let Some(reason) = cfg.unsupported_protocol_reason() {
                return Err(reason);
            }
            (
                cfg.transport(),
                cfg.effective_pow_for_action_from_sender(action, Some(&trade_pk_hex)),
            )
        }
        None => (Transport::Nip44Direct, pow),
    };
    let pow = effective_pow.max(pow);
    validate_pow_ceiling(pow)?;

    // Resolve and connect daemon relays BEFORE wrapping/mining so connection
    // latency never eats into the daemon's 10-second freshness window.
    let client = crate::stores::nostr_client::get_client()
        .ok_or_else(|| "Nostr client not initialized.".to_string())?;
    let mut candidate_relays: Vec<String> = node_relays.to_vec();
    if candidate_relays.is_empty() {
        candidate_relays = crate::stores::relay::specialty::resolve_p2p_relay_urls();
    }
    if candidate_relays.is_empty() {
        return Err("No Mostro relays configured for this daemon.".to_string());
    }
    let connected_relays =
        crate::stores::relay::specialty::ensure_p2p_relays_connected_for(&client, &candidate_relays)
            .await;
    let target_relays = if connected_relays.is_empty() {
        candidate_relays
    } else {
        connected_relays
    };
    // Wait boundedly for at least one target relay WebSocket handshake BEFORE
    // wrapping/signing/PoW mining so cold connects never consume `mostrod`'s
    // 10-second `FRESHNESS_SECS` window.
    await_any_relay_connected(&client, &target_relays, std::time::Duration::from_secs(3)).await;

    // Up to 2 attempts: initial direct send + 1 fast re-wrap retry on transient
    // socket drop when PoW is light enough to stay fresh.
    let max_attempts: u8 = if pow <= 12 { 2 } else { 1 };
    let mut last_err = String::new();

    for attempt in 1..=max_attempts {
        // For NIP-44 direct, NIP-40 expiration is mandatory (30 days, matching daemon `dm_days`).
        let expiration = if transport == Transport::Nip44Direct {
            Some(default_dm_expiration())
        } else {
            None
        };
        let opts = WrapOptions {
            pow,
            expiration,
            signed: true,
        };

        let start_secs = crate::platform::timestamp::now_secs();
        let event = wrap_mostro_message_async(
            transport,
            message.clone(),
            identity_keys.clone(),
            trade_keys.clone(),
            node_pubkey,
            opts,
        )
        .await?;
        let elapsed_secs = crate::platform::timestamp::now_secs().saturating_sub(start_secs);
        if elapsed_secs >= MAX_WRAP_FRESHNESS_SECS {
            return Err(format!(
                "Signing/PoW mining took {elapsed_secs}s (exceeded daemon 10s freshness window). Please retry or switch to a daemon with lower PoW."
            ));
        }

        let publish_res = crate::stores::nostr_client::send_presigned_event_confirmed_with_timeout(
            event,
            target_relays.clone(),
            DIRECT_SEND_RELAY_TIMEOUT,
        )
        .await?;

        if !publish_res.successful_relays.is_empty() {
            return Ok(());
        }

        let summary = format_relay_failures(&publish_res.failed_relays);
        last_err = format!("No Mostro relay accepted the message ({summary})");
        if attempt < max_attempts && !is_permanent_relay_rejection(&publish_res.failed_relays) {
            log::warn!(
                "mostro: direct send attempt {attempt}/{max_attempts} failed transiently ({summary}); re-wrapping fresh and retrying"
            );
            crate::platform::timer::sleep_ms(300).await;
            continue;
        }
        break;
    }

    Err(last_err)
}

/// Wait boundedly until at least one relay in `relays` reports
/// `RelayStatus::Connected` (returns immediately if one is already connected).
async fn await_any_relay_connected(
    client: &nostr_sdk::prelude::Client,
    relays: &[String],
    timeout: std::time::Duration,
) {
    let parsed: Vec<nostr::types::RelayUrl> = relays
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .collect();
    if parsed.is_empty() {
        return;
    }
    let deadline = universal_time::Instant::now() + timeout;
    loop {
        for url in &parsed {
            if let Ok(Some(relay)) = client.relay(url.clone()).await
                && relay.status() == nostr_sdk::prelude::RelayStatus::Connected
            {
                return;
            }
        }
        if universal_time::Instant::now() >= deadline {
            return;
        }
        crate::platform::timer::sleep_ms(50).await;
    }
}

#[cfg(not(target_arch = "wasm32"))]
async fn wrap_mostro_message_async(
    transport: Transport,
    message: Message,
    identity_keys: nostr::key::Keys,
    trade_keys: nostr::key::Keys,
    node_pubkey: PublicKey,
    opts: WrapOptions,
) -> Result<Event, String> {
    if opts.pow > 0 && transport == Transport::Nip44Direct {
        return tokio::task::spawn_blocking(move || {
            mostro_core::transport::wrap_message_nip44(
                &message,
                &identity_keys,
                &trade_keys,
                node_pubkey,
                opts,
            )
            .map_err(|e| format!("mostro {transport} wrap failed: {e}"))
        })
        .await
        .map_err(|e| format!("mostro PoW worker failed: {e}"))?;
    }
    mostro_core::transport::wrap_message_with(
        transport,
        &message,
        &identity_keys,
        &trade_keys,
        node_pubkey,
        opts,
    )
    .await
    .map_err(|e| format!("mostro {transport} wrap failed: {e}"))
}

#[cfg(target_arch = "wasm32")]
async fn wrap_mostro_message_async(
    transport: Transport,
    message: Message,
    identity_keys: nostr::key::Keys,
    trade_keys: nostr::key::Keys,
    node_pubkey: PublicKey,
    opts: WrapOptions,
) -> Result<Event, String> {
    // Yield one animation frame before synchronous WASM PoW grinding so the
    // UI paints the active spinner / "Mining PoW…" stage cleanly.
    if opts.pow > 0 {
        crate::platform::timer::sleep_ms(16).await;
    }
    mostro_core::transport::wrap_message_with(
        transport,
        &message,
        &identity_keys,
        &trade_keys,
        node_pubkey,
        opts,
    )
    .await
    .map_err(|e| format!("mostro {transport} wrap failed: {e}"))
}

/// Default NIP-40 expiration stamped on v2 (kind-14) direct messages when
/// the caller doesn't supply one: 30 days, matching the daemon's `dm_days`.
/// Keeps kind-14 events from lingering on relays forever.
pub(super) fn default_dm_expiration() -> Timestamp {
    Timestamp::from_secs(crate::platform::timestamp::now_secs().saturating_add(30 * 86_400))
}

/// True if `cfg_pubkey_str` (hex or npub) refers to the same key as
/// `node_pubkey`. Used to confirm the active config matches the daemon we're
/// about to address before trusting its `protocol_version`.
pub(super) fn matches_pubkey(cfg_pubkey_str: &str, node_pubkey: &PublicKey) -> bool {
    if cfg_pubkey_str.is_empty() {
        return false;
    }
    PublicKey::from_hex(cfg_pubkey_str)
        .or_else(|_| PublicKey::from_bech32(cfg_pubkey_str))
        .map(|pk| &pk == node_pubkey)
        .unwrap_or(false)
}

/// Resolve the configured daemon's pubkey from the persisted node config.
///
/// Reads the `MOSTRO_NODE_CONFIG` GlobalSignal, so it must be called from
/// inside the Dioxus runtime. Returns `None` when no daemon is configured
/// or the stored pubkey does not parse. Callers MUST treat `None` as
/// "refuse every inbound message" (fail closed): without an expected key
/// there is nothing to authenticate a sender against.
pub fn configured_daemon_pubkey() -> Option<PublicKey> {
    let cfg = super::super::node_config::try_get()?;
    super::super::helpers::parse_node_pubkey(&cfg.pubkey).ok()
}

/// Pure sender gate for an unwrapped Mostro envelope.
///
/// The daemon holds ONE keypair, which signs both the seal (the NIP-59
/// signed layer, surfaced as [`UnwrappedMessage::identity`]) and the rumor
/// ([`UnwrappedMessage::sender`]); on the kind-14 transport both are the
/// event author. An envelope is therefore the daemon's only when BOTH equal
/// `expected_daemon`. Anything else — a seal signed by any other key, or a
/// rumor attributed to any other key — is a forgery and must be refused
/// before its action or payload can touch trade state.
///
/// Why `identity` is the load-bearing check: on the gift-wrap path the
/// rumor travels inside the seal, NIP-44-encrypted to the receiver under
/// the seal signer's key, so only the holder of `seal.pubkey` can have
/// produced it; `sender` is authenticated transitively through that seal.
/// Both are checked so a future daemon that splits its keys fails closed
/// here, loudly, instead of silently passing.
pub fn is_daemon_message(unwrapped: &UnwrappedMessage, expected_daemon: &PublicKey) -> bool {
    unwrapped.identity == *expected_daemon && unwrapped.sender == *expected_daemon
}

/// Try to unwrap an incoming Mostro envelope addressed to `receiver_keys`,
/// accepting it only if it was signed by `expected_daemon`.
///
/// Dispatches on the event kind via `mostro_core::transport::unwrap_incoming`:
/// kind 1059 → NIP-59 gift-wrap unwrap; kind 14 → NIP-44 direct unwrap (the
/// v2 transport). Both yield the same transport-agnostic `UnwrappedMessage`,
/// whose seal signer and rumor author are then checked against
/// `expected_daemon` ([`is_daemon_message`]).
///
/// Returns `Ok(None)` when the envelope is not addressed to this key (NIP-44
/// decrypt fails) — the expected "not for me" signal when polling multiple
/// candidate trade keys — or when the event is not a Mostro transport kind.
/// Returns `Err(_)` on structural problems (invalid JSON, signature
/// mismatch, malformed tuple) AND when the sender is not `expected_daemon`:
/// a forged `PayInvoice`, restore or cancel must never reach trade state, so
/// callers that `continue` on `Err` are already correct.
///
/// Logs an informational note if the incoming message carries a protocol
/// version newer than the one we've audited; the wire types are additive so
/// processing continues regardless. See the Bug #12 checklist above.
pub async fn unwrap_mostro_response_from(
    event: &Event,
    receiver_keys: &nostr::key::Keys,
    expected_daemon: &PublicKey,
) -> Result<Option<UnwrappedMessage>, String> {
    // Protocol v2 (`mostro-core 0.18+`) speaks NIP-44 direct (`kind: 14`)
    // exclusively; ignore legacy NIP-59 GiftWraps (`kind: 1059`) and all other
    // event kinds so unrelated events never hit Mostro unwrap.
    if event.kind != NostrKind::PrivateDirectMessage {
        return Ok(None);
    }
    let unwrapped = mostro_core::transport::unwrap_incoming(event, receiver_keys)
        .await
        .map_err(|e| format!("mostro unwrap failed: {e}"))?;

    // Protocol version check. mostro-core's PROTOCOL_VER is pub(crate) so we
    // can't import it — hardcode the current expected version here. Update
    // this constant when bumping the mostro-core dependency.
    //
    // Bug #12 fix: when bumping mostro-core, verify:
    //   1. EXPECTED_PROTOCOL_VER in this file matches the new PROTOCOL_VER.
    //   2. New Action variants are handled in apply_mostro_action_from (client.rs).
    //   3. New Payload variants are handled in apply_mostro_action_from.
    //   4. New CantDoReason variants are translated in helpers::cant_do_message.
    //   5. Run `cargo test stores::mostro::client::tests::test_conformance_every_action_status_matches_golden_table`
    //      and update the golden table if new actions were added.
    //
    // Both `1` and `2` are legitimate inbound: gift-wrap (v1) daemons downgrade
    // their replies to version 1 server-side (`stamp_protocol_version`), while
    // NIP-44-direct (v2) daemons and our own outbound stamp version 2. So this
    // is informational only — the wire types are additive and we process
    // regardless. The constant exists to detect a future mostro-core bump that
    // stamps a version we haven't audited.
    if let Some(ref msg) = unwrapped {
        // Sender authentication comes FIRST: nothing below (and no caller)
        // may act on a message that was not signed by the daemon.
        if !is_daemon_message(msg, expected_daemon) {
            log::warn!(
                "mostro: refused message from non-daemon sender \
                 (seal signer {}, rumor author {}, expected {}, action {:?}, event {})",
                msg.identity,
                msg.sender,
                expected_daemon,
                msg.message.inner_action(),
                event.id
            );
            return Err("mostro unwrap refused: sender is not the configured daemon".to_string());
        }

        const EXPECTED_PROTOCOL_VER: u8 = 2;
        let incoming_ver = msg.message.get_inner_message_kind().version;
        // v1 (gift-wrap daemon replies) and v2 (nip44-direct + our own) are
        // both expected. Only flag genuinely unknown future versions.
        if incoming_ver > EXPECTED_PROTOCOL_VER {
            log::info!(
                "Mostro protocol version newer than expected: incoming message \
                 version {} > known {}. Processing anyway (wire types are \
                 additive); audit new variants per Bug #12 checklist.",
                incoming_ver,
                EXPECTED_PROTOCOL_VER
            );
        }
    }

    Ok(unwrapped)
}

/// Validate an inbound daemon response against `expected_request_id` using
/// `mostro_core::prelude::validate_response`, while also enforcing `request_id`
/// correlation on `Payload::CantDo` (which `validate_response` short-circuits
/// before checking `request_id`) and optionally requiring an exact `Some(id)`
/// match even on actions that `validate_response` allows as server pushes.
///
/// Returns `Ok(())` when the message belongs to our in-flight request (including
/// a request-correlated `CantDo` refusal so the caller can surface it), or
/// `Err(reason)` when the message is uncorrelated / unsolicited and must be
/// ignored by the RPC watcher.
pub fn validate_correlated_rpc_reply(
    message: &Message,
    expected_request_id: Option<u64>,
    require_exact_request_id: bool,
) -> Result<(), String> {
    let inner = message.get_inner_message_kind();
    match mostro_core::prelude::validate_response(message, expected_request_id) {
        Ok(()) => {
            if require_exact_request_id
                && let Some(expected) = expected_request_id
                && inner.request_id != Some(expected)
            {
                return Err(format!(
                    "response missing exact request_id {expected} (got {:?})",
                    inner.request_id
                ));
            }
            Ok(())
        }
        Err(MostroError::MostroCantDo(_)) => {
            // `mostro_core::validate_response` returns `MostroCantDo` before
            // checking `expected_request_id`. Enforce request_id correlation so
            // an unrelated or unsolicited `CantDo` cannot abort our RPC.
            if let Some(expected) = expected_request_id
                && inner.request_id != Some(expected)
            {
                return Err(format!(
                    "CantDo request_id mismatch: expected {expected}, got {:?}",
                    inner.request_id
                ));
            }
            Ok(())
        }
        Err(other) => Err(other.to_string()),
    }
}

/// Config-resolved form of [`unwrap_mostro_response_from`]: the expected
/// daemon is read from the persisted node config
/// ([`configured_daemon_pubkey`]) instead of being passed in.
///
/// Fails closed (`Err`) when no daemon is configured, so a caller that
/// cannot supply the key explicitly is never left accepting messages from
/// anyone. Prefer the explicit `*_from` form where the daemon key is
/// already in scope.
pub async fn unwrap_mostro_response(
    event: &Event,
    receiver_keys: &nostr::key::Keys,
) -> Result<Option<UnwrappedMessage>, String> {
    let Some(expected_daemon) = configured_daemon_pubkey() else {
        log::warn!("mostro: no daemon configured; refusing inbound event {}", event.id);
        return Err("mostro unwrap refused: no daemon configured".to_string());
    };
    unwrap_mostro_response_from(event, receiver_keys, &expected_daemon).await
}

/// Resolve the current daemon's wire transport + pubkey from the persisted
/// `MOSTRO_NODE_CONFIG`. Returns `(Transport::GiftWrap, None)` when no config
/// is set yet (pre-login / first run), which keeps every filter on the v1
/// path — safe for all existing daemons.
///
/// Read reactively in component bodies so subscriptions rebuild when the
/// daemon's `protocol_version` changes (transport flip). The background
/// monitor reads it once at startup inside its spawned task.
pub(super) fn current_transport_and_daemon() -> (Transport, Option<PublicKey>) {
    match super::super::node_config::try_get() {
        Some(cfg) => {
            let transport = cfg.transport();
            let daemon_pk = PublicKey::from_hex(&cfg.pubkey)
                .or_else(|_| PublicKey::from_bech32(&cfg.pubkey))
                .ok();
            (transport, daemon_pk)
        }
        None => (Transport::Nip44Direct, None),
    }
}

#[cfg(test)]
mod pow_ceiling_tests {
    use super::*;

    #[test]
    fn validate_pow_ceiling_enforces_bound() {
        assert!(validate_pow_ceiling(0).is_ok());
        assert!(validate_pow_ceiling(AUTO_POW_CEILING).is_ok());
        assert!(validate_pow_ceiling(AUTO_POW_CEILING + 1).is_err());
    }

    #[test]
    fn permanent_relay_rejection_classification() {
        assert!(is_permanent_relay_rejection(&[(
            "wss://relay.example".to_string(),
            "pow: difficulty 12 is less than 16".to_string()
        )]));
        assert!(is_permanent_relay_rejection(&[(
            "wss://relay.example".to_string(),
            "rate-limited: slow down".to_string()
        )]));
        assert!(is_permanent_relay_rejection(&[(
            "wss://relay.example".to_string(),
            "restricted: pubkey not allowed".to_string()
        )]));
        assert!(!is_permanent_relay_rejection(&[(
            "wss://relay.example".to_string(),
            "Relay send timed out after 5s".to_string()
        )]));
        assert!(!is_permanent_relay_rejection(&[(
            "wss://relay.example".to_string(),
            "connection reset by peer".to_string()
        )]));
    }

    #[test]
    fn format_relay_failures_truncates_and_handles_empty() {
        assert_eq!(format_relay_failures(&[]), "no target relays responded");
        let summary = format_relay_failures(&[
            ("wss://r1".into(), "timeout".into()),
            ("wss://r2".into(), "pow: too low".into()),
        ]);
        assert_eq!(summary, "wss://r1: timeout; wss://r2: pow: too low");
    }

    #[test]
    fn validate_correlated_rpc_reply_enforces_request_id_and_cant_do_correlation() {
        let oid = uuid::Uuid::new_v4();

        // Matching request_id on AddInvoice passes.
        let ok_add = Message::new_order(Some(oid), Some(42), None, Action::AddInvoice, None);
        assert!(validate_correlated_rpc_reply(&ok_add, Some(42), false).is_ok());
        assert!(validate_correlated_rpc_reply(&ok_add, Some(42), true).is_ok());

        // Missing request_id on AddInvoice (e.g. unsolicited Payload::Peer) fails closed.
        let unsolicited_peer = Message::new_order(
            Some(oid),
            None,
            None,
            Action::AddInvoice,
            Some(Payload::Peer(Peer::new(String::new(), None))),
        );
        assert!(validate_correlated_rpc_reply(&unsolicited_peer, Some(42), false).is_err());

        // Mismatched request_id fails closed.
        let wrong_id = Message::new_order(Some(oid), Some(99), None, Action::AddInvoice, None);
        assert!(validate_correlated_rpc_reply(&wrong_id, Some(42), false).is_err());

        // Unsolicited push (`PayerDeclared` with `request_id: None`) passes when
        // `require_exact_request_id == false`, but is rejected when `true`.
        let push_payer = Message::new_order(Some(oid), None, None, Action::PayerDeclared, None);
        assert!(validate_correlated_rpc_reply(&push_payer, Some(42), false).is_ok());
        assert!(validate_correlated_rpc_reply(&push_payer, Some(42), true).is_err());

        // Correlated `CantDo` passes; wrong/missing `request_id` on `CantDo` is rejected!
        let cant_do_ok = Message::cant_do(
            Some(oid),
            Some(42),
            Some(Payload::CantDo(Some(CantDoReason::PriceTooStale))),
        );
        let cant_do_wrong = Message::cant_do(
            Some(oid),
            Some(7),
            Some(Payload::CantDo(Some(CantDoReason::PriceTooStale))),
        );
        let cant_do_none = Message::cant_do(
            Some(oid),
            None,
            Some(Payload::CantDo(Some(CantDoReason::PriceTooStale))),
        );
        assert!(validate_correlated_rpc_reply(&cant_do_ok, Some(42), true).is_ok());
        assert!(validate_correlated_rpc_reply(&cant_do_wrong, Some(42), true).is_err());
        assert!(validate_correlated_rpc_reply(&cant_do_none, Some(42), true).is_err());
    }
}

