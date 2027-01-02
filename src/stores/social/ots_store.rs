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
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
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

static OTS_UPGRADE_POLLER_NEXT_GEN: AtomicU64 = AtomicU64::new(1);
static OTS_UPGRADE_POLLER_RUNNING_GEN: AtomicU64 = AtomicU64::new(0);

/// Serializes synchronous read-modify-write mutations of per-account pending
/// OTS stamps so concurrent `stamp_event_with_ots`, `verify_ots_for_target`,
/// and `poll_pending_ots_upgrades` calls never lose updates (`W3-P1-06`).
static PENDING_STAMPS_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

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
    let pk = if dioxus::core::Runtime::try_current().is_some() {
        auth_store::AUTH_STATE.peek().pubkey.clone()
    } else {
        auth_store::mirrored_pubkey()
    };
    pk.map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
}

fn load_pending_stamps_unlocked(pubkey_hex: &str) -> Vec<PendingOtsStamp> {
    let key = pending_storage_key(pubkey_hex);
    let now = now_secs();
    let mut entries = storage::get::<Vec<PendingOtsStamp>>(&key).unwrap_or_default();
    let orig_len = entries.len();
    entries.retain(|s| now.saturating_sub(s.submitted_at) <= PENDING_OTS_TTL_SECS);
    if entries.len() != orig_len {
        save_pending_stamps_unlocked(pubkey_hex, &entries);
    }
    entries
}

fn save_pending_stamps_unlocked(pubkey_hex: &str, entries: &[PendingOtsStamp]) {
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

fn load_pending_stamps(pubkey_hex: &str) -> Vec<PendingOtsStamp> {
    let _guard = PENDING_STAMPS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    load_pending_stamps_unlocked(pubkey_hex)
}

fn upsert_pending_stamp(pubkey_hex: &str, stamp: PendingOtsStamp) {
    let _guard = PENDING_STAMPS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut entries = load_pending_stamps_unlocked(pubkey_hex);
    entries.retain(|s| s.target_event_id != stamp.target_event_id);
    entries.push(stamp);
    save_pending_stamps_unlocked(pubkey_hex, &entries);
}

fn remove_pending_stamp_for_owner(owner_pubkey_hex: &str, target_event_id_hex: &str) {
    let _guard = PENDING_STAMPS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut entries = load_pending_stamps_unlocked(owner_pubkey_hex);
    let before = entries.len();
    entries.retain(|s| s.target_event_id != target_event_id_hex);
    if entries.len() != before {
        save_pending_stamps_unlocked(owner_pubkey_hex, &entries);
    }
}

fn find_pending_stamp_for_owner(
    owner_pubkey_hex: &str,
    target_event_id_hex: &str,
) -> Option<PendingOtsStamp> {
    load_pending_stamps(owner_pubkey_hex)
        .into_iter()
        .find(|s| s.target_event_id == target_event_id_hex)
}

/// Merge the delta of a background upgrade poll into the latest persisted
/// pending stamps for `owner_pubkey`:
/// - Drops any `target_event_id` in `confirmed_ids`.
/// - Advances `last_polled_at` on surviving polled entries whose `submitted_at`
///   matches the polled snapshot (`polled_updates: event_id -> (submitted_at, last_polled_at)`).
/// - Preserves any newly inserted stamps (or newer re-submissions) added
///   concurrently while the poll was awaiting network I/O (`W3-P1-06`).
fn merge_pending_stamp_poll_results(
    current: Vec<PendingOtsStamp>,
    confirmed_ids: &HashSet<String>,
    polled_updates: &HashMap<String, (u64, u64)>,
) -> Vec<PendingOtsStamp> {
    let mut merged = Vec::with_capacity(current.len());
    for mut entry in current {
        if confirmed_ids.contains(&entry.target_event_id) {
            continue;
        }
        if let Some(&(snapshot_submitted_at, new_last_polled_at)) =
            polled_updates.get(&entry.target_event_id)
            && entry.submitted_at == snapshot_submitted_at
        {
            entry.last_polled_at = entry.last_polled_at.max(new_last_polled_at);
        }
        merged.push(entry);
    }
    merged
}

fn apply_poll_pending_stamps_delta(
    owner_pubkey_hex: &str,
    confirmed_ids: &HashSet<String>,
    polled_updates: &HashMap<String, (u64, u64)>,
) {
    if confirmed_ids.is_empty() && polled_updates.is_empty() {
        return;
    }
    let _guard = PENDING_STAMPS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let current = load_pending_stamps_unlocked(owner_pubkey_hex);
    let merged = merge_pending_stamp_poll_results(current, confirmed_ids, polled_updates);
    save_pending_stamps_unlocked(owner_pubkey_hex, &merged);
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
    owner_pubkey_hex: &str,
    session_gen: u64,
) -> Result<(), String> {
    if !auth_store::session_current(session_gen) || !*nostr_client::HAS_SIGNER.peek() {
        return Err("Session changed before publishing confirmed OTS event".to_string());
    }
    let expected_pubkey = nostr::key::PublicKey::from_hex(owner_pubkey_hex)
        .map_err(|_| "Invalid active account pubkey".to_string())?;
    let event_id = EventId::from_hex(&stamp.target_event_id)
        .map_err(|_| "Invalid target event ID".to_string())?;
    let relay_hint = stamp.relay_hint.clone().or_else(default_relay_hint);
    let builder = build_confirmed_ots_event_builder(
        event_id,
        stamp.target_kind,
        relay_hint.as_deref(),
        upgraded_ots,
    )?;
    publish_queue::enqueue_builder_for_session(
        builder,
        QueueEventType::Other("ots".to_string()),
        Some(expected_pubkey),
        session_gen,
        None,
    )
    .await?;
    Ok(())
}

/// Poll all locally persisted pending OTS stamps for the active account, publishing
/// `kind 1040` (`Kind::OpenTimestamps`) only once Bitcoin-confirmed and header-verified.
///
/// Returns the number of newly confirmed and published `kind 1040` proofs.
pub async fn poll_pending_ots_upgrades() -> usize {
    let session_gen = auth_store::session_generation();
    if !*nostr_client::HAS_SIGNER.peek() {
        return 0;
    }
    let Some(owner_pubkey) = active_pubkey_hex() else {
        return 0;
    };
    let stamps = load_pending_stamps(&owner_pubkey);
    if stamps.is_empty() {
        return 0;
    }

    let mut confirmed_ids: HashSet<String> = HashSet::new();
    let mut polled_updates: HashMap<String, (u64, u64)> = HashMap::new();
    let mut published = 0usize;

    for stamp in stamps {
        if !auth_store::session_current(session_gen) {
            break;
        }
        match try_upgrade_pending_stamp(&stamp).await {
            Ok(Some((upgraded_ots, verified))) => {
                if !auth_store::session_current(session_gen) {
                    break;
                }
                match publish_confirmed_ots_for_stamp(
                    &stamp,
                    &upgraded_ots,
                    &owner_pubkey,
                    session_gen,
                )
                .await
                {
                    Ok(()) => {
                        published += 1;
                        confirmed_ids.insert(stamp.target_event_id.clone());
                        if auth_store::session_current(session_gen) {
                            remove_pending_stamp_for_owner(&owner_pubkey, &stamp.target_event_id);
                            store_terminal_verdict_for_session(
                                &stamp.target_event_id,
                                verified,
                                session_gen,
                            );
                        }
                    }
                    Err(err) => {
                        log::warn!(
                            "Failed to publish upgraded OTS proof for {}: {}",
                            stamp.target_event_id,
                            err
                        );
                        polled_updates.insert(
                            stamp.target_event_id.clone(),
                            (stamp.submitted_at, now_secs()),
                        );
                    }
                }
            }
            Ok(None) => {
                polled_updates.insert(
                    stamp.target_event_id.clone(),
                    (stamp.submitted_at, now_secs()),
                );
            }
            Err(err) => {
                log::debug!(
                    "OTS upgrade poll skipped for {}: {}",
                    stamp.target_event_id,
                    err
                );
                polled_updates.insert(
                    stamp.target_event_id.clone(),
                    (stamp.submitted_at, now_secs()),
                );
            }
        }
    }

    if auth_store::session_current(session_gen) {
        apply_poll_pending_stamps_delta(&owner_pubkey, &confirmed_ids, &polled_updates);
    }
    published
}

/// Start the self-terminating background OTS calendar upgrade poller if not already running.
/// Exits automatically once the active account has no remaining locally pending OTS stamps.
pub fn ensure_upgrade_poller_started() {
    struct PollerRunningGuard(u64);
    impl Drop for PollerRunningGuard {
        fn drop(&mut self) {
            let _ = OTS_UPGRADE_POLLER_RUNNING_GEN.compare_exchange(
                self.0,
                0,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
        }
    }

    let mut my_gen = OTS_UPGRADE_POLLER_NEXT_GEN.fetch_add(1, Ordering::SeqCst);
    if my_gen == 0 {
        my_gen = OTS_UPGRADE_POLLER_NEXT_GEN.fetch_add(1, Ordering::SeqCst);
    }
    if OTS_UPGRADE_POLLER_RUNNING_GEN
        .compare_exchange(0, my_gen, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let guard = PollerRunningGuard(my_gen);
    crate::platform::spawn::spawn_forever_catch_unwind("ots_upgrade_poller", async move {
        let _guard = guard;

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
            if active_pubkey_hex().as_deref() != Some(pk.as_str())
                || load_pending_stamps(&pk).is_empty()
            {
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
    let session_gen = auth_store::session_generation();
    let owner_pubkey = active_pubkey_hex();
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
            if auth_store::session_current(session_gen)
                && let Some(ref owner_pk) = owner_pubkey
                && let Some(pending_stamp) = find_pending_stamp_for_owner(owner_pk, &key)
            {
                ensure_upgrade_poller_started();
                let v = OtsVerdict::Pending {
                    calendars: pending_stamp.calendars,
                };
                store_terminal_verdict_for_session(&key, v.clone(), session_gen);
                return v;
            }
            let v = OtsVerdict::NetworkError {
                message: format!("Relay fetch failed: {e}"),
                checked_at: now_secs(),
            };
            store_terminal_verdict_for_session(&key, v.clone(), session_gen);
            return v;
        }
    };

    if !auth_store::session_current(session_gen) {
        return OtsVerdict::NotStamped;
    }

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
                            if auth_store::session_current(session_gen) {
                                if let Some(ref owner_pk) = owner_pubkey {
                                    remove_pending_stamp_for_owner(owner_pk, &key);
                                }
                                store_terminal_verdict_for_session(
                                    &key,
                                    verified.clone(),
                                    session_gen,
                                );
                            }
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

    if !auth_store::session_current(session_gen) {
        return OtsVerdict::NotStamped;
    }

    // Check locally persisted pending stamp (and attempt upgrade when due or forced).
    if let Some(ref owner_pk) = owner_pubkey
        && let Some(mut local_pending) = find_pending_stamp_for_owner(owner_pk, &key)
    {
        let should_poll = force_refresh
            || now_secs().saturating_sub(local_pending.last_polled_at) >= OTS_POLL_INTERVAL_SECS;
        if should_poll && *nostr_client::HAS_SIGNER.peek() {
            let upgrade_res = try_upgrade_pending_stamp(&local_pending).await;
            if !auth_store::session_current(session_gen) {
                return OtsVerdict::NotStamped;
            }
            if let Ok(Some((upgraded_ots, verified))) = upgrade_res
                && publish_confirmed_ots_for_stamp(
                    &local_pending,
                    &upgraded_ots,
                    owner_pk,
                    session_gen,
                )
                .await
                .is_ok()
            {
                if auth_store::session_current(session_gen) {
                    remove_pending_stamp_for_owner(owner_pk, &key);
                    store_terminal_verdict_for_session(&key, verified.clone(), session_gen);
                }
                return verified;
            }
            if !auth_store::session_current(session_gen) {
                return OtsVerdict::NotStamped;
            }
            local_pending.last_polled_at = now_secs();
            upsert_pending_stamp(owner_pk, local_pending.clone());
        }
        if auth_store::session_current(session_gen) {
            ensure_upgrade_poller_started();
        }
        for cal in local_pending.calendars {
            if !best_pending.contains(&cal) {
                best_pending.push(cal);
            }
        }
    }

    if records.is_empty() && best_pending.is_empty() {
        let v = OtsVerdict::NotStamped;
        store_terminal_verdict_for_session(&key, v.clone(), session_gen);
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
    store_terminal_verdict_for_session(&key, verdict.clone(), session_gen);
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
    let session_gen = auth_store::session_generation();
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in to timestamp an event with OpenTimestamps.".to_string());
    }
    let Some(owner_pubkey) = active_pubkey_hex() else {
        return Err("Sign in to timestamp an event with OpenTimestamps.".to_string());
    };
    let expected_pubkey = nostr::key::PublicKey::from_hex(&owner_pubkey)
        .map_err(|_| "Invalid active account pubkey.".to_string())?;
    let key = target_event_id_hex.trim().to_ascii_lowercase();
    let event_id = EventId::from_hex(&key).map_err(|_| "Invalid event ID".to_string())?;
    let resolved_kind = resolve_target_kind(&event_id, target_kind).await;
    if !auth_store::session_current(session_gen) {
        return Err("Session changed before stamping event.".to_string());
    }
    is_stampable_event_kind(resolved_kind)?;
    let digest = event_id.to_bytes();

    let client = http_client().map_err(|e| format!("HTTP client error: {e}"))?;
    let mut calendar_bytes = None;
    let mut last_err = String::new();
    for url in OTS_CALENDARS {
        if !auth_store::session_current(session_gen) {
            return Err("Session changed while contacting OpenTimestamps calendars.".to_string());
        }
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
    if !auth_store::session_current(session_gen) {
        return Err("Session changed before processing OTS calendar response.".to_string());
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
            publish_queue::enqueue_builder_for_session(
                builder,
                QueueEventType::Other("ots".to_string()),
                Some(expected_pubkey),
                session_gen,
                None,
            )
            .await?;
            if auth_store::session_current(session_gen) {
                remove_pending_stamp_for_owner(&owner_pubkey, &key);
                store_terminal_verdict_for_session(&key, verified.clone(), session_gen);
            }
            return Ok(verified);
        }
    }

    if !auth_store::session_current(session_gen) {
        return Err("Session changed before saving pending OTS stamp.".to_string());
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
    upsert_pending_stamp(&owner_pubkey, pending_stamp);
    ensure_upgrade_poller_started();

    let verdict = OtsVerdict::Pending {
        calendars: eval.pending_calendars,
    };
    store_terminal_verdict_for_session(&key, verdict.clone(), session_gen);
    Ok(verdict)
}

fn store_terminal_verdict_for_session(key: &str, verdict: OtsVerdict, session_gen: u64) {
    if !auth_store::session_current(session_gen) {
        return;
    }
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

    fn make_pending_stamp(id: &str, submitted_at: u64, last_polled_at: u64) -> PendingOtsStamp {
        PendingOtsStamp {
            target_event_id: id.to_string(),
            target_kind: Some(1),
            relay_hint: None,
            pending_ots_b64: "AA==".to_string(),
            calendars: vec!["https://a.pool.opentimestamps.org".to_string()],
            submitted_at,
            last_polled_at,
        }
    }

    #[test]
    fn merge_pending_stamp_poll_results_preserves_concurrent_inserts_and_drops_confirmed() {
        let current = vec![
            make_pending_stamp("ev_confirmed", 100, 100),
            make_pending_stamp("ev_surviving", 100, 100),
            // Concurrently replaced with a newer submission timestamp during poll:
            make_pending_stamp("ev_resubmitted", 250, 250),
            // Brand-new stamp added concurrently during the poll pass:
            make_pending_stamp("ev_concurrent_new", 300, 300),
        ];
        let confirmed_ids = HashSet::from(["ev_confirmed".to_string()]);
        let polled_updates = HashMap::from([
            ("ev_surviving".to_string(), (100u64, 220u64)),
            ("ev_resubmitted".to_string(), (100u64, 220u64)),
        ]);

        let merged = merge_pending_stamp_poll_results(current, &confirmed_ids, &polled_updates);
        assert_eq!(merged.len(), 3);
        assert!(
            !merged.iter().any(|s| s.target_event_id == "ev_confirmed"),
            "confirmed stamp must be removed"
        );
        let surviving = merged
            .iter()
            .find(|s| s.target_event_id == "ev_surviving")
            .expect("surviving stamp kept");
        assert_eq!(surviving.last_polled_at, 220);

        let resubmitted = merged
            .iter()
            .find(|s| s.target_event_id == "ev_resubmitted")
            .expect("newer resubmitted stamp kept");
        assert_eq!(
            resubmitted.last_polled_at, 250,
            "stale poll update must not overwrite a newer resubmitted stamp"
        );

        let concurrent_new = merged
            .iter()
            .find(|s| s.target_event_id == "ev_concurrent_new")
            .expect("concurrently added stamp must not be clobbered");
        assert_eq!(concurrent_new.submitted_at, 300);
    }

    #[test]
    fn store_terminal_verdict_for_session_rejects_stale_session_writes() {
        let mut vdom = VirtualDom::new(|| rsx! {});
        vdom.rebuild_in_place();
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let current_gen = auth_store::session_generation();
        let stale_gen = current_gen.wrapping_add(1);
        let test_key = "ab".repeat(32);

        OTS_VERDICT_STORE.resolve().remove_entry(&test_key);
        store_terminal_verdict_for_session(
            &test_key,
            OtsVerdict::Pending {
                calendars: vec!["https://a.pool.opentimestamps.org".to_string()],
            },
            stale_gen,
        );
        assert!(
            OTS_VERDICT_STORE.resolve().peek_entry(&test_key).is_none(),
            "stale session generation must never write verdicts into OTS_VERDICT_STORE"
        );

        store_terminal_verdict_for_session(&test_key, OtsVerdict::NotStamped, current_gen);
        assert_eq!(
            OTS_VERDICT_STORE.resolve().peek_entry(&test_key),
            Some(OtsVerdict::NotStamped)
        );
        OTS_VERDICT_STORE.resolve().remove_entry(&test_key);
    }
}
