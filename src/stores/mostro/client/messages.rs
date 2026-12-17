#![allow(unused_imports)]
use super::*;
use crate::stores::nostr_client;
use crate::stores::publish_queue::{self, types::QueueEventType};
use mostro_core::prelude::*;
use nostr::prelude::*;
use nostr_sdk::prelude::Kind as NostrKind;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

/// Send a Mostro `Message` to a daemon.
///
/// The message is wrapped (NIP-59 gift-wrap for v1 daemons, NIP-44 direct
/// for v2 daemons) using `mostro_core::transport::wrap_message_with`, which
/// dispatches on the resolved [`Transport`]. The transport is looked up from
/// the persisted `MOSTRO_NODE_CONFIG` for the given `node_pubkey`, defaulting
/// to gift-wrap when the daemon's `protocol_version` is unknown or 1 — this
/// preserves the pre-v2 behaviour for all existing daemons.
///
/// For NIP-44 direct (v2), a NIP-40 `expiration` tag is mandatory on the
/// wire (mostro `TRANSPORT_V2_SPEC`); when the caller passes `None` we
/// stamp the same 30-day default (`dm_days`) the daemon applies.
///
/// The wrapped event is enqueued in the publish queue with
/// `QueueEventType::Mostro` (labeled "Mostro Sync" in the queue UI — it is
/// daemon protocol traffic, not a user-authored DM). In privacy mode, the
/// caller passes the SAME `Keys` for both `identity_keys` and `trade_keys`.
#[allow(deprecated)] // Transport::GiftWrap: v1 must keep working until mostrod 0.19
pub async fn send_mostro_message(
    message: &Message,
    identity_keys: &nostr::key::Keys,
    trade_keys: &nostr::key::Keys,
    node_pubkey: PublicKey,
    node_relays: &[String],
    pow: u8,
) -> Result<(), String> {
    // Resolve the wire transport + per-action PoW from the current node
    // config. The active daemon's pubkey must match `node_pubkey`; if it
    // doesn't (e.g. mid switch), fall back to gift-wrap + the caller's `pow`
    // so we never silently mis-pair a v2 daemon onto the v1 path.
    let (transport, effective_pow) = match super::super::node_config::try_get() {
        Some(cfg)
            if matches_pubkey(&cfg.pubkey, &node_pubkey) =>
        {
            // Phase 2d: per-action PoW policy. On a v2 transport, first-contact
            // actions (NewOrder/TakeBuy/TakeSell) use max(pow, pow_first_contact)
            // — matching the daemon's spam-gate lanes (mostro spam_gate.rs).
            // The daemon doesn't advertise pow_first_contact today, so this
            // falls back to `pow` in practice.
            let action = &message.get_inner_message_kind().action;
            (cfg.transport(), cfg.effective_pow_for_action(action))
        }
        _ => (Transport::Nip44Direct, pow),
    };
    // The caller-resolved `pow` is the trusted baseline (it may have just
    // fetched a fresh value via resolve_effective_pow). Use the action-aware
    // value only when it exceeds the baseline — never grind less than the
    // daemon's advertised base `pow`.
    let pow = effective_pow.max(pow);

    // For NIP-44 direct, NIP-40 expiration is mandatory. Default to 30 days
    // (mostro `dm_days`) when the caller didn't specify one. Gift-wrap has
    // no such requirement; leave it `None` to preserve existing behaviour.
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

    let event = mostro_core::transport::wrap_message_with(
        transport,
        message,
        identity_keys,
        trade_keys,
        node_pubkey,
        opts,
    )
    .await
    .map_err(|e| format!("mostro {transport} wrap failed: {e}"))?;

    publish_queue::enqueue_targeted(
        event,
        QueueEventType::Mostro,
        node_relays.to_vec(),
        HashMap::new(),
    )
    .await?;
    Ok(())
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
    // Only attempt Mostro transports (1059 gift-wrap, 14 nip44-direct). Other
    // kinds — including kind 14 events from NIP-17 peer chat, which must be
    // handled by the dedicated chat path — are "not for us" here.
    if event.kind != NostrKind::GiftWrap && event.kind != NostrKind::PrivateDirectMessage {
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

