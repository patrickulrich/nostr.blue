//! Pure-Rust NIP-03 OpenTimestamps (`kind 1040`) Verification & Stamping Store
//!
//! Security & lifecycle invariants:
//! - [`OTS_VERDICT_STORE`] stores **terminal verdicts only** (`Verified`, `Pending`, `Invalid`,
//!   `NetworkError { checked_at }` with a 5-minute retry cooldown). Never writes a `Verifying`
//!   sentinel into the reactive store.
//! - Pending OpenTimestamps calendar commitments are persisted **locally only** in
//!   `platform::storage` (per pubkey) and upgraded in the background via
//!   `GET <calendar>/timestamp/<commitment>`. A NIP-03 `kind 1040` (`Kind::OpenTimestamps`)
//!   event is published **only** once the proof upgrades to a Bitcoin-confirmed attestation
//!   verified against Bitcoin block headers.
//! - Refuses stamping private, draft, DM, ephemeral, wallet, or OTS event kinds so sensitive
//!   event IDs are never leaked to public OpenTimestamps calendars or relays.
//! - Uses `platform::http::http_client()` + user's configured Mempool endpoint
//!   (`settings_store::get_mempool_endpoint`) so self-hosted Mempool and Tor/SOCKS5 proxies
//!   are respected automatically.

use crate::platform::http::http_client;
use crate::platform::storage;
use crate::platform::timestamp::now_secs;
use crate::services::mempool;
use crate::stores::auth_store;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client;
use crate::stores::publish_queue;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::relay;
use crate::stores::settings_store;
use base64::Engine;
use dioxus::prelude::*;
use nostr::event::{EventBuilder, EventId, Kind, Tag};
use nostr::filter::Filter;
use nostrblue_protocol::CompactSortExt;
use nostrblue_protocol::ots::{
    evaluate_ots_proof, parse_nip03_ots_event, upgrade_ots_proof_with_calendar_response,
    verify_bitcoin_header_commitment_with_hash, wrap_calendar_response_as_ots,
};
use nostrblue_protocol::validation::is_public_media_url;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const NETWORK_ERROR_COOLDOWN_SECS: u64 = 300;
const OTS_POLL_INTERVAL_SECS: u64 = 180;
const PENDING_OTS_TTL_SECS: u64 = 7 * 24 * 60 * 60;
const MAX_PENDING_OTS_STAMPS: usize = 128;
const PENDING_STORAGE_KEY_PREFIX: &str = "nb_ots_pending_v1:";

const OTS_CALENDARS: &[&str] = &[
    "https://a.pool.opentimestamps.org/digest",
    "https://b.pool.opentimestamps.org/digest",
];

static OTS_UPGRADE_POLLER_RUNNING: AtomicBool = AtomicBool::new(false);

/// Locally persisted pending OpenTimestamps calendar submission awaiting Bitcoin confirmation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PendingOtsStamp {
    target_event_id: String,
    target_kind: Option<u16>,
    relay_hint: Option<String>,
    pending_ots_b64: String,
    calendars: Vec<String>,
    submitted_at: u64,
    last_polled_at: u64,
}

/// Terminal verification verdict for a target event's NIP-03 OpenTimestamps proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OtsVerdict {
    /// Cryptographically anchored in a Bitcoin block header matching the OTS Merkle root.
    Verified {
        block_height: u64,
        block_time: u64,
        block_hash: String,
    },
    /// Valid `.ots` proof submitted to calendar server(s), awaiting Bitcoin block confirmation.
    Pending { calendars: Vec<String> },
    /// No NIP-03 `kind 1040` proof exists for this event yet.
    NotStamped,
    /// Proof failed structural or cryptographic verification.
    Invalid(String),
    /// Transient HTTP / Mempool failure; retried after 5 minutes.
    NetworkError { message: String, checked_at: u64 },
}

/// Public account-independent O(1) reactive OTS verdict cache keyed by target `event_id_hex`.
pub static OTS_VERDICT_STORE: GlobalEntityStore<String, OtsVerdict> =
    Global::new(|| EntityMap::new(512));

/// Read a cached terminal verdict reactively (O(1)).
pub fn get_ots_verdict_tracked(event_id_hex: &str) -> Option<OtsVerdict> {
    dioxus::core::Runtime::try_current()?;
    OTS_VERDICT_STORE
        .resolve()
        .get_tracked(&event_id_hex.to_ascii_lowercase())
}

/// Reject private, draft, direct-message, wallet, ephemeral, and OTS attestation kinds
/// before submitting any digest to public OpenTimestamps calendars or publishing `kind 1040`.
pub fn is_stampable_event_kind(kind: Option<u16>) -> Result<(), String> {
    let Some(k) = kind else {
        return Ok(());
    };
    let rejected_reason = match k {
        4 | 13 | 14 | 15 | 444 | 445 | 1059 => {
            Some("Private messages and sealed/gift-wrapped events cannot be OpenTimestamps-stamped.")
        }
        1040 => Some("OpenTimestamps attestation events (kind 1040) cannot be re-stamped."),
        7374 | 7375 | 7376 | 17375 => {
            Some("Private wallet events cannot be OpenTimestamps-stamped.")
        }
        20000..=29999 => Some("Ephemeral events cannot be OpenTimestamps-stamped."),
        30024 | 31234 => Some("Private drafts cannot be OpenTimestamps-stamped."),
        30078 => Some("Private app-specific data events cannot be OpenTimestamps-stamped."),
        _ => None,
    };
    if let Some(reason) = rejected_reason {
        return Err(reason.to_string());
    }
    Ok(())
}

fn bytes_to_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn pending_storage_key(pubkey_hex: &str) -> String {
    format!(
        "{PENDING_STORAGE_KEY_PREFIX}{}",
        pubkey_hex.trim().to_ascii_lowercase()
    )
}

fn active_pubkey_hex() -> Option<String> {
    auth_store::get_pubkey()
        .map(|pk| pk.trim().to_ascii_lowercase())
        .filter(|pk| !pk.is_empty())
}

fn load_pending_stamps(pubkey_hex: &str) -> Vec<PendingOtsStamp> {
    let key = pending_storage_key(pubkey_hex);
    let now = now_secs();
    let mut entries = storage::get::<Vec<PendingOtsStamp>>(&key).unwrap_or_default();
    let orig_len = entries.len();
    entries.retain(|s| now.saturating_sub(s.submitted_at) <= PENDING_OTS_TTL_SECS);
    if entries.len() != orig_len {
        save_pending_stamps(pubkey_hex, &entries);
    }
    entries
}

fn save_pending_stamps(pubkey_hex: &str, entries: &[PendingOtsStamp]) {
    let key = pending_storage_key(pubkey_hex);
    if entries.is_empty() {
        let _ = storage::delete(&key);
        return;
    }
    let mut bounded: Vec<PendingOtsStamp> = entries.to_vec();
    if bounded.len() > MAX_PENDING_OTS_STAMPS {
        bounded.sort_compact_by(|a, b| b.submitted_at.cmp(&a.submitted_at));
        bounded.truncate(MAX_PENDING_OTS_STAMPS);
    }
    if let Err(err) = storage::set(&key, &bounded) {
        log::warn!("Failed to persist pending OTS stamps: {err}");
    }
}

fn upsert_pending_stamp(pubkey_hex: &str, stamp: PendingOtsStamp) {
    let mut entries = load_pending_stamps(pubkey_hex);
    entries.retain(|s| s.target_event_id != stamp.target_event_id);
    entries.push(stamp);
    save_pending_stamps(pubkey_hex, &entries);
}

fn remove_pending_stamp_for_active_user(target_event_id_hex: &str) {
    let Some(pk) = active_pubkey_hex() else {
        return;
    };
    let mut entries = load_pending_stamps(&pk);
    let before = entries.len();
    entries.retain(|s| s.target_event_id != target_event_id_hex);
    if entries.len() != before {
        save_pending_stamps(&pk, &entries);
    }
}

fn find_pending_stamp_for_active_user(target_event_id_hex: &str) -> Option<PendingOtsStamp> {
    let pk = active_pubkey_hex()?;
    load_pending_stamps(&pk)
        .into_iter()
        .find(|s| s.target_event_id == target_event_id_hex)
}

fn default_relay_hint() -> Option<String> {
    relay::nip65::get_write_relays()
        .into_iter()
        .map(|r| r.trim().to_string())
        .find(|r| r.starts_with("wss://") || r.starts_with("ws://"))
}

/// Build a NIP-03 `kind 1040` (`Kind::OpenTimestamps`) event builder from a
/// **Bitcoin-confirmed** `.ots` proof.
///
/// Fails closed if the proof does not contain a confirmed Bitcoin block
/// commitment or still carries unconfirmed pending calendar attestations.
fn build_confirmed_ots_event_builder(
    event_id: EventId,
    target_kind: Option<u16>,
    relay_hint: Option<&str>,
    confirmed_ots_bytes: &[u8],
) -> Result<EventBuilder, String> {
    let digest = event_id.to_bytes();
    let eval = evaluate_ots_proof(confirmed_ots_bytes, &digest)
        .map_err(|e| format!("Invalid confirmed OTS proof: {e}"))?;
    if eval.bitcoin_commitments.is_empty() {
        return Err("Refusing to publish NIP-03 kind 1040 without a confirmed Bitcoin commitment.".to_string());
    }
    if !eval.pending_calendars.is_empty() || !eval.pending_commitments.is_empty() {
        return Err("Refusing to publish NIP-03 kind 1040 with pending calendar attestations.".to_string());
    }

    let b64 = base64::engine::general_purpose::STANDARD.encode(confirmed_ots_bytes);
    let e_tag = match relay_hint
        .map(str::trim)
        .filter(|r| r.starts_with("wss://") || r.starts_with("ws://"))
    {
        Some(hint) => Tag::custom("e", vec![event_id.to_hex(), hint.to_string()]),
        None => Tag::event(event_id),
    };
    let mut tags = vec![
        e_tag,
        Tag::custom("alt", vec!["opentimestamps attestation".to_string()]),
    ];
    if let Some(k) = target_kind {
        tags.push(Tag::custom("k", vec![k.to_string()]));
    }
    Ok(EventBuilder::new(Kind::OpenTimestamps, b64).tags(tags))
}

async fn verify_bitcoin_commitments(
    commitments: &[(u64, [u8; 32])],
    endpoint: &str,
) -> Result<OtsVerdict, (Option<String>, Option<String>)> {
    let mut last_invalid: Option<String> = None;
    let mut last_net_err: Option<String> = None;
    for &(height, expected_root) in commitments {
        match mempool::get_block_hash(endpoint, height).await {
            Ok(hash) => match mempool::get_block_header_hex(endpoint, &hash).await {
                Ok(header_hex) => {
                    match verify_bitcoin_header_commitment_with_hash(
                        &header_hex,
                        Some(&hash),
                        &expected_root,
                    ) {
                        Ok(block_time) => {
                            return Ok(OtsVerdict::Verified {
                                block_height: height,
                                block_time,
                                block_hash: hash,
                            });
                        }
                        Err(err) => last_invalid = Some(err.to_string()),
                    }
                }
                Err(err) => last_net_err = Some(err),
            },
            Err(err) => last_net_err = Some(err),
        }
    }
    Err((last_invalid, last_net_err))
}

/// Poll each pending calendar commitment (`GET <calendar>/timestamp/<hex(commitment)>`)
/// and return `(upgraded_ots_bytes, OtsVerdict::Verified)` once a calendar returns
/// a Bitcoin-confirmed branch whose block header verifies against Mempool.
async fn try_upgrade_pending_stamp(
    stamp: &PendingOtsStamp,
) -> Result<Option<(Vec<u8>, OtsVerdict)>, String> {
    let event_id = EventId::from_hex(&stamp.target_event_id)
        .map_err(|_| "Invalid pending OTS target event ID".to_string())?;
    let digest = event_id.to_bytes();
    let pending_bytes = base64::engine::general_purpose::STANDARD
        .decode(stamp.pending_ots_b64.trim())
        .map_err(|e| format!("Corrupt pending OTS base64: {e}"))?;
    let eval = evaluate_ots_proof(&pending_bytes, &digest)
        .map_err(|e| format!("Invalid pending OTS proof: {e}"))?;
    let endpoint = settings_store::get_mempool_endpoint();

    // Defensive: if the stored proof already has a clean Bitcoin-only commitment, verify it.
    if !eval.bitcoin_commitments.is_empty()
        && eval.pending_commitments.is_empty()
        && let Ok(verified) = verify_bitcoin_commitments(&eval.bitcoin_commitments, &endpoint).await
    {
        return Ok(Some((pending_bytes, verified)));
    }

    if eval.pending_commitments.is_empty() {
        return Ok(None);
    }

    let client = http_client().map_err(|e| format!("HTTP client error: {e}"))?;
    for pending in &eval.pending_commitments {
        let base = pending.calendar_url.trim().trim_end_matches('/');
        if !is_public_media_url(base) {
            log::debug!("Skipping non-public OTS calendar URL: {base}");
            continue;
        }
        let commitment_hex = bytes_to_hex_lower(&pending.commitment);
        let url = format!("{base}/timestamp/{commitment_hex}");
        let req = client
            .get(&url)
            .header("Accept", "application/vnd.opentimestamps.v1");
        match crate::platform::http::send_with_timeout(req, "OTS calendar timestamp upgrade").await {
            Ok(resp) if resp.status().as_u16() == 404 => {
                // Standard OpenTimestamps calendar status while awaiting Bitcoin block confirmation.
                continue;
            }
            Ok(resp) if resp.status().is_success() => {
                let Ok(tail_ops) =
                    crate::platform::http::read_response_bytes_bounded(resp, 64 * 1024).await
                else {
                    continue;
                };
                if tail_ops.is_empty() {
                    continue;
                }
                match upgrade_ots_proof_with_calendar_response(
                    &pending_bytes,
                    &digest,
                    base,
                    &pending.commitment,
                    &tail_ops,
                ) {
                    Ok(upgraded_ots) => {
                        let upgraded_eval = evaluate_ots_proof(&upgraded_ots, &digest)
                            .map_err(|e| format!("Upgraded OTS evaluation failed: {e}"))?;
                        if let Ok(verified) = verify_bitcoin_commitments(
                            &upgraded_eval.bitcoin_commitments,
                            &endpoint,
                        )
                        .await
                        {
                            return Ok(Some((upgraded_ots, verified)));
                        }
                    }
                    Err(nostrblue_protocol::ots::OtsError::NotYetConfirmed) => continue,
                    Err(e) => {
                        log::debug!("OTS calendar upgrade branch rejected for {base}: {e}");
                    }
                }
            }
            Ok(resp) => {
                log::debug!("OTS calendar {base} returned HTTP {}", resp.status());
            }
            Err(e) => {
                log::debug!("OTS calendar {base} upgrade poll failed: {e}");
            }
        }
    }

    Ok(None)
}

async fn publish_confirmed_ots_for_stamp(
    stamp: &PendingOtsStamp,
    upgraded_ots: &[u8],
    session_gen: u64,
) -> Result<(), String> {
    if !auth_store::session_current(session_gen) || !*nostr_client::HAS_SIGNER.peek() {
        return Err("Session changed before publishing confirmed OTS event".to_string());
    }
    let event_id = EventId::from_hex(&stamp.target_event_id)
        .map_err(|_| "Invalid target event ID".to_string())?;
    let relay_hint = stamp.relay_hint.clone().or_else(default_relay_hint);
    let builder = build_confirmed_ots_event_builder(
        event_id,
        stamp.target_kind,
        relay_hint.as_deref(),
        upgraded_ots,
    )?;
    publish_queue::enqueue_builder(builder, QueueEventType::Other("ots".to_string())).await?;
    Ok(())
}

/// Poll all locally persisted pending OTS stamps for the active account, publishing
/// `kind 1040` (`Kind::OpenTimestamps`) only once Bitcoin-confirmed and header-verified.
///
/// Returns the number of newly confirmed and published `kind 1040` proofs.
pub async fn poll_pending_ots_upgrades() -> usize {
    if !*nostr_client::HAS_SIGNER.peek() {
        return 0;
    }
    let Some(pubkey_hex) = active_pubkey_hex() else {
        return 0;
    };
    let session_gen = auth_store::session_generation();
    let stamps = load_pending_stamps(&pubkey_hex);
    if stamps.is_empty() {
        return 0;
    }

    let mut remaining = Vec::with_capacity(stamps.len());
    let mut published = 0usize;

    for mut stamp in stamps {
        if !auth_store::session_current(session_gen) {
            return published;
        }
        match try_upgrade_pending_stamp(&stamp).await {
            Ok(Some((upgraded_ots, verified))) => {
                match publish_confirmed_ots_for_stamp(&stamp, &upgraded_ots, session_gen).await {
                    Ok(()) => {
                        published += 1;
                        store_terminal_verdict(&stamp.target_event_id, verified);
                    }
                    Err(err) => {
                        log::warn!(
                            "Failed to publish upgraded OTS proof for {}: {}",
                            stamp.target_event_id,
                            err
                        );
                        stamp.last_polled_at = now_secs();
                        remaining.push(stamp);
                    }
                }
            }
            Ok(None) => {
                stamp.last_polled_at = now_secs();
                remaining.push(stamp);
            }
            Err(err) => {
                log::debug!(
                    "OTS upgrade poll skipped for {}: {}",
                    stamp.target_event_id,
                    err
                );
                stamp.last_polled_at = now_secs();
                remaining.push(stamp);
            }
        }
    }

    if auth_store::session_current(session_gen) {
        save_pending_stamps(&pubkey_hex, &remaining);
    }
    published
}

/// Start the self-terminating background OTS calendar upgrade poller if not already running.
/// Exits automatically once the active account has no remaining locally pending OTS stamps.
pub fn ensure_upgrade_poller_started() {
    if OTS_UPGRADE_POLLER_RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    crate::platform::spawn::spawn_forever_catch_unwind("ots_upgrade_poller", async move {
        struct ResetFlag;
        impl Drop for ResetFlag {
            fn drop(&mut self) {
                OTS_UPGRADE_POLLER_RUNNING.store(false, Ordering::Release);
            }
        }
        let _guard = ResetFlag;

        loop {
            crate::platform::timer::sleep(Duration::from_secs(OTS_POLL_INTERVAL_SECS)).await;
            if !*nostr_client::HAS_SIGNER.peek() {
                break;
            }
            let Some(pk) = active_pubkey_hex() else {
                break;
            };
            if load_pending_stamps(&pk).is_empty() {
                break;
            }
            let _ = poll_pending_ots_upgrades().await;
            if load_pending_stamps(&pk).is_empty() {
                break;
            }
        }
    });
}

/// Fetch `kind 1040` proofs for `target_event_id_hex` and verify cryptographically against Bitcoin headers.
///
/// Also inspects locally persisted pending calendar stamps for the active account,
/// upgrading and publishing `kind 1040` once confirmed on Bitcoin.
pub async fn verify_ots_for_target(
    target_event_id_hex: &str,
    force_refresh: bool,
) -> OtsVerdict {
    let key = target_event_id_hex.trim().to_ascii_lowercase();
    let Ok(event_id) = EventId::from_hex(&key) else {
        return OtsVerdict::Invalid("Invalid event ID hex".to_string());
    };
    let target_bytes = event_id.to_bytes();

    if !force_refresh
        && dioxus::core::Runtime::try_current().is_some()
        && let Some(cached) = OTS_VERDICT_STORE.resolve().peek_entry(&key)
    {
        match &cached {
            OtsVerdict::Verified { .. } => return cached,
            OtsVerdict::NetworkError { checked_at, .. }
                if now_secs().saturating_sub(*checked_at) < NETWORK_ERROR_COOLDOWN_SECS =>
            {
                return cached;
            }
            _ => {}
        }
    }

    let filter = Filter::new()
        .kind(Kind::OpenTimestamps)
        .event(event_id)
        .limit(10);
    let events = match nostr_client::fetch_events_db_merge(filter, Duration::from_secs(6)).await {
        Ok(evs) => evs,
        Err(e) => {
            if let Some(pending_stamp) = find_pending_stamp_for_active_user(&key) {
                ensure_upgrade_poller_started();
                let v = OtsVerdict::Pending {
                    calendars: pending_stamp.calendars,
                };
                store_terminal_verdict(&key, v.clone());
                return v;
            }
            let v = OtsVerdict::NetworkError {
                message: format!("Relay fetch failed: {e}"),
                checked_at: now_secs(),
            };
            store_terminal_verdict(&key, v.clone());
            return v;
        }
    };

    let records: Vec<_> = events.iter().filter_map(parse_nip03_ots_event).collect();
    let endpoint = settings_store::get_mempool_endpoint();
    let mut best_pending: Vec<String> = Vec::new();
    let mut last_invalid: Option<String> = None;
    let mut last_net_err: Option<String> = None;

    for rec in &records {
        match evaluate_ots_proof(&rec.ots_bytes, &target_bytes) {
            Ok(eval) => {
                if !eval.bitcoin_commitments.is_empty() {
                    match verify_bitcoin_commitments(&eval.bitcoin_commitments, &endpoint).await {
                        Ok(verified) => {
                            remove_pending_stamp_for_active_user(&key);
                            store_terminal_verdict(&key, verified.clone());
                            return verified;
                        }
                        Err((inv, net)) => {
                            if inv.is_some() {
                                last_invalid = inv;
                            }
                            if net.is_some() {
                                last_net_err = net;
                            }
                        }
                    }
                }
                for cal in eval.pending_calendars {
                    if !best_pending.contains(&cal) {
                        best_pending.push(cal);
                    }
                }
            }
            Err(err) => last_invalid = Some(err.to_string()),
        }
    }

    // Check locally persisted pending stamp (and attempt upgrade when due or forced).
    if let Some(mut local_pending) = find_pending_stamp_for_active_user(&key) {
        let should_poll = force_refresh
            || now_secs().saturating_sub(local_pending.last_polled_at) >= OTS_POLL_INTERVAL_SECS;
        if should_poll && *nostr_client::HAS_SIGNER.peek() {
            let session_gen = auth_store::session_generation();
            if let Ok(Some((upgraded_ots, verified))) =
                try_upgrade_pending_stamp(&local_pending).await
                && publish_confirmed_ots_for_stamp(&local_pending, &upgraded_ots, session_gen)
                    .await
                    .is_ok()
            {
                remove_pending_stamp_for_active_user(&key);
                store_terminal_verdict(&key, verified.clone());
                return verified;
            }
            if let Some(pk) = active_pubkey_hex() {
                local_pending.last_polled_at = now_secs();
                upsert_pending_stamp(&pk, local_pending.clone());
            }
        }
        ensure_upgrade_poller_started();
        for cal in local_pending.calendars {
            if !best_pending.contains(&cal) {
                best_pending.push(cal);
            }
        }
    }

    if records.is_empty() && best_pending.is_empty() {
        let v = OtsVerdict::NotStamped;
        store_terminal_verdict(&key, v.clone());
        return v;
    }

    let verdict = if !best_pending.is_empty() {
        OtsVerdict::Pending {
            calendars: best_pending,
        }
    } else if let Some(msg) = last_net_err {
        OtsVerdict::NetworkError {
            message: msg,
            checked_at: now_secs(),
        }
    } else {
        OtsVerdict::Invalid(last_invalid.unwrap_or_else(|| "Unverifiable OTS proof".to_string()))
    };
    store_terminal_verdict(&key, verdict.clone());
    verdict
}

async fn resolve_target_kind(event_id: &EventId, explicit_kind: Option<u16>) -> Option<u16> {
    if explicit_kind.is_some() {
        return explicit_kind;
    }
    if let Some(cached) = crate::stores::event_cache::get_note(event_id) {
        return Some(cached.event.kind.as_u16());
    }
    if let Some(client) = nostr_client::get_client()
        && let Ok(Some(ev)) = client.database().event_by_id(event_id).await
    {
        return Some(ev.kind.as_u16());
    }
    None
}

/// Submit an event ID's 32-byte digest to OpenTimestamps calendar servers.
///
/// Per NIP-03, unconfirmed pending calendar attestations are **persisted locally**
/// and polled in the background (`GET <calendar>/timestamp/<commitment>`); a
/// `kind 1040` (`Kind::OpenTimestamps`) event is published only once Bitcoin-confirmed.
pub async fn stamp_event_with_ots(
    target_event_id_hex: &str,
    target_kind: Option<u16>,
) -> Result<OtsVerdict, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in to timestamp an event with OpenTimestamps.".to_string());
    }
    let Some(pubkey_hex) = active_pubkey_hex() else {
        return Err("Sign in to timestamp an event with OpenTimestamps.".to_string());
    };
    let key = target_event_id_hex.trim().to_ascii_lowercase();
    let event_id = EventId::from_hex(&key).map_err(|_| "Invalid event ID".to_string())?;
    let resolved_kind = resolve_target_kind(&event_id, target_kind).await;
    is_stampable_event_kind(resolved_kind)?;
    let digest = event_id.to_bytes();
    let session_gen = auth_store::session_generation();

    let client = http_client().map_err(|e| format!("HTTP client error: {e}"))?;
    let mut calendar_bytes = None;
    let mut last_err = String::new();
    for url in OTS_CALENDARS {
        let req = client
            .post(*url)
            .header("Accept", "application/vnd.opentimestamps.v1")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(digest.to_vec());
        match crate::platform::http::send_with_timeout(req, "OTS calendar digest submit").await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(bytes) =
                    crate::platform::http::read_response_bytes_bounded(resp, 64 * 1024).await
                    && !bytes.is_empty()
                {
                    calendar_bytes = Some(bytes);
                    break;
                }
            }
            Ok(resp) => last_err = format!("Calendar HTTP {}", resp.status()),
            Err(e) => last_err = format!("Calendar request failed: {e}"),
        }
    }
    let ops = calendar_bytes
        .ok_or_else(|| format!("All OpenTimestamps calendars failed ({last_err})"))?;
    let ots_file = wrap_calendar_response_as_ots(&digest, &ops);
    let eval = evaluate_ots_proof(&ots_file, &digest)
        .map_err(|e| format!("Calendar returned malformed OTS response: {e}"))?;
    let relay_hint = default_relay_hint();

    // If the response already contains a clean Bitcoin-only commitment, verify and publish now.
    if !eval.bitcoin_commitments.is_empty() && eval.pending_commitments.is_empty() {
        let endpoint = settings_store::get_mempool_endpoint();
        if let Ok(verified) = verify_bitcoin_commitments(&eval.bitcoin_commitments, &endpoint).await {
            if !auth_store::session_current(session_gen) {
                return Err("Session changed before publishing OTS proof.".to_string());
            }
            let builder = build_confirmed_ots_event_builder(
                event_id,
                resolved_kind,
                relay_hint.as_deref(),
                &ots_file,
            )?;
            publish_queue::enqueue_builder(builder, QueueEventType::Other("ots".to_string())).await?;
            remove_pending_stamp_for_active_user(&key);
            store_terminal_verdict(&key, verified.clone());
            return Ok(verified);
        }
    }

    if eval.pending_commitments.is_empty() {
        return Err("Calendar response did not contain a valid pending commitment.".to_string());
    }

    let now = now_secs();
    let pending_stamp = PendingOtsStamp {
        target_event_id: key.clone(),
        target_kind: resolved_kind,
        relay_hint,
        pending_ots_b64: base64::engine::general_purpose::STANDARD.encode(&ots_file),
        calendars: eval.pending_calendars.clone(),
        submitted_at: now,
        last_polled_at: now,
    };
    upsert_pending_stamp(&pubkey_hex, pending_stamp);
    ensure_upgrade_poller_started();

    let verdict = OtsVerdict::Pending {
        calendars: eval.pending_calendars,
    };
    store_terminal_verdict(&key, verdict.clone());
    Ok(verdict)
}

fn store_terminal_verdict(key: &str, verdict: OtsVerdict) {
    if dioxus::core::Runtime::try_current().is_some() {
        OTS_VERDICT_STORE
            .resolve()
            .insert_entry(key.to_string(), verdict);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostrblue_protocol::ots::{ATTESTATION_BITCOIN_TAG, ATTESTATION_PENDING_TAG};

    fn write_varuint(buf: &mut Vec<u8>, mut value: u64) {
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            buf.push(byte);
            if value == 0 {
                break;
            }
        }
    }

    #[test]
    fn is_stampable_event_kind_refuses_private_draft_dm_ephemeral_and_ots_kinds() {
        for forbidden in [
            4u16, 13, 14, 15, 444, 445, 1040, 1059, 7374, 7375, 7376, 17375, 20000, 22242, 24133,
            29999, 30024, 30078, 31234,
        ] {
            assert!(
                is_stampable_event_kind(Some(forbidden)).is_err(),
                "kind {forbidden} must not be stampable"
            );
        }
        for allowed in [1u16, 16, 1111, 30023, 30402, 30818] {
            assert!(
                is_stampable_event_kind(Some(allowed)).is_ok(),
                "kind {allowed} should be stampable"
            );
        }
        assert!(is_stampable_event_kind(None).is_ok());
    }

    #[test]
    fn build_confirmed_ots_event_builder_rejects_pending_only_proof() {
        let eid = EventId::from_slice(&[0x42; 32]).unwrap();
        let cal = b"https://a.pool.opentimestamps.org";
        let mut payload = Vec::new();
        write_varuint(&mut payload, cal.len() as u64);
        payload.extend_from_slice(cal);
        let mut ops = Vec::new();
        ops.push(0x00);
        ops.extend_from_slice(&ATTESTATION_PENDING_TAG);
        write_varuint(&mut ops, payload.len() as u64);
        ops.extend_from_slice(&payload);
        let pending_ots = wrap_calendar_response_as_ots(&eid.to_bytes(), &ops);

        let err = build_confirmed_ots_event_builder(
            eid,
            Some(1),
            Some("wss://relay.example"),
            &pending_ots,
        )
        .expect_err("pending-only OTS must never build a kind 1040 event");
        assert!(err.contains("confirmed Bitcoin"));
    }

    #[test]
    fn build_confirmed_ots_event_builder_emits_kind_1040_with_relay_hint_and_k_tag() {
        let eid = EventId::from_slice(&[0x77; 32]).unwrap();
        let mut height_payload = Vec::new();
        write_varuint(&mut height_payload, 840_000);
        let mut ops = Vec::new();
        ops.push(0x00);
        ops.extend_from_slice(&ATTESTATION_BITCOIN_TAG);
        write_varuint(&mut ops, height_payload.len() as u64);
        ops.extend_from_slice(&height_payload);
        let confirmed_ots = wrap_calendar_response_as_ots(&eid.to_bytes(), &ops);

        let builder = build_confirmed_ots_event_builder(
            eid,
            Some(30023),
            Some("wss://relay.example"),
            &confirmed_ots,
        )
        .expect("confirmed Bitcoin OTS should build cleanly");
        assert_eq!(builder.kind, Kind::OpenTimestamps);
        assert_eq!(
            builder.content,
            base64::engine::general_purpose::STANDARD.encode(&confirmed_ots)
        );
        assert!(builder.tags.iter().any(|t| {
            let s = t.as_slice();
            s.len() >= 3 && s[0] == "e" && s[1] == eid.to_hex() && s[2] == "wss://relay.example"
        }));
        assert!(builder.tags.iter().any(|t| {
            let s = t.as_slice();
            s.len() >= 2 && s[0] == "k" && s[1] == "30023"
        }));
    }
}
