//! Pure-Rust NIP-03 OpenTimestamps (`kind 1040`) Verification & Stamping Store
//!
//! Security & caching invariant:
//! - [`OTS_VERDICT_STORE`] stores **terminal verdicts only** (`Verified`, `Pending`, `Invalid`,
//!   `NetworkError { checked_at }` with a 5-minute retry cooldown). Never writes a `Verifying`
//!   sentinel into the reactive store.
//! - Uses `platform::http::http_client()` + user's configured Mempool endpoint (`settings_store::get_mempool_endpoint`)
//!   so self-hosted Mempool and Tor/SOCKS5 proxies are respected automatically.

use crate::platform::http::http_client;
use crate::platform::timestamp::now_secs;
use crate::services::mempool;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client;
use crate::stores::publish_queue;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::settings_store;
use base64::Engine;
use dioxus::prelude::*;
use nostr::event::{EventBuilder, EventId, Kind, Tag};
use nostr::filter::Filter;
use nostrblue_protocol::ots::{
    evaluate_ots_proof, parse_nip03_ots_event, verify_bitcoin_header_commitment_with_hash,
    wrap_calendar_response_as_ots, KIND_NIP03_OTS,
};
use std::time::Duration;

const NETWORK_ERROR_COOLDOWN_SECS: u64 = 300;
const OTS_CALENDARS: &[&str] = &[
    "https://a.pool.opentimestamps.org/digest",
    "https://b.pool.opentimestamps.org/digest",
];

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

/// Fetch `kind 1040` proofs for `target_event_id_hex` and verify cryptographically against Bitcoin headers.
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
        .kind(Kind::Custom(KIND_NIP03_OTS))
        .event(event_id)
        .limit(10);
    let events = match nostr_client::fetch_events_db_merge(filter, Duration::from_secs(6)).await {
        Ok(evs) => evs,
        Err(e) => {
            let v = OtsVerdict::NetworkError {
                message: format!("Relay fetch failed: {e}"),
                checked_at: now_secs(),
            };
            store_terminal_verdict(&key, v.clone());
            return v;
        }
    };

    let records: Vec<_> = events.iter().filter_map(parse_nip03_ots_event).collect();
    if records.is_empty() {
        let v = OtsVerdict::NotStamped;
        store_terminal_verdict(&key, v.clone());
        return v;
    }

    let endpoint = settings_store::get_mempool_endpoint();
    let mut best_pending: Vec<String> = Vec::new();
    let mut last_invalid: Option<String> = None;
    let mut last_net_err: Option<String> = None;

    for rec in &records {
        match evaluate_ots_proof(&rec.ots_bytes, &target_bytes) {
            Ok(eval) => {
                for (height, expected_root) in eval.bitcoin_commitments {
                    match mempool::get_block_hash(&endpoint, height).await {
                        Ok(hash) => match mempool::get_block_header_hex(&endpoint, &hash).await {
                            Ok(header_hex) => {
                                match verify_bitcoin_header_commitment_with_hash(
                                    &header_hex,
                                    Some(&hash),
                                    &expected_root,
                                ) {
                                    Ok(block_time) => {
                                        let verified = OtsVerdict::Verified {
                                            block_height: height,
                                            block_time,
                                            block_hash: hash,
                                        };
                                        store_terminal_verdict(&key, verified.clone());
                                        return verified;
                                    }
                                    Err(err) => last_invalid = Some(err.to_string()),
                                }
                            }
                            Err(err) => last_net_err = Some(err),
                        },
                        Err(err) => last_net_err = Some(err),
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

/// Submit an event ID's 32-byte digest to OpenTimestamps calendar servers and publish a NIP-03 `kind 1040` event.
pub async fn stamp_event_with_ots(
    target_event_id_hex: &str,
    target_kind: Option<u16>,
) -> Result<OtsVerdict, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in to publish an OpenTimestamps proof.".to_string());
    }
    let key = target_event_id_hex.trim().to_ascii_lowercase();
    let event_id = EventId::from_hex(&key).map_err(|_| "Invalid event ID".to_string())?;
    let digest = event_id.to_bytes();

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
    let b64 = base64::engine::general_purpose::STANDARD.encode(&ots_file);

    let mut tags = vec![
        Tag::event(event_id),
        Tag::custom("alt", vec!["opentimestamps attestation".to_string()]),
    ];
    if let Some(k) = target_kind {
        tags.push(Tag::custom("k", vec![k.to_string()]));
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_NIP03_OTS), b64).tags(tags);
    publish_queue::enqueue_builder(builder, QueueEventType::Other("ots".to_string())).await?;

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
