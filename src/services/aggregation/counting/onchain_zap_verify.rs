//! Fail-closed Esplora verifier for NIP-BC (`kind:8333`) on-chain Bitcoin zaps.
//!
//! Security & privacy invariants:
//! - Strictly opt-in via `settings.payments.enable_onchain_zap_verification == true`.
//!   When disabled, ZERO network requests are issued and verification fails closed.
//! - Honors `settings.payments.esplora_endpoint` verbatim with NO clearnet fallback
//!   if a custom endpoint is configured (or fails closed if the custom endpoint is
//!   malformed). Uses [`DEFAULT_ESPLORA_ENDPOINT`] only when no custom endpoint is set.
//! - Routes all HTTP requests through [`crate::platform::http::http_client`] so
//!   Tor/SOCKS5h proxy settings and bounded response limits are enforced on every platform.
//! - Cryptographically verifies the `kind:8333` Nostr event signature, 64-hex `txid`,
//!   and non-self-zap invariant via [`nostrblue_protocol::nips::nip_bc::parse_onchain_zap_event`],
//!   then verifies on-chain outputs against the recipient's deterministic NIP-BC Taproot
//!   scriptPubKey (`OP_1 <tweak(recipient_pk)>`), strictly excluding any output matching
//!   the sender's Taproot scriptPubKey.
//! - Unconfirmed (`status.confirmed == false`) transactions return
//!   [`OnchainZapStatus::Pending`] and are STRICTLY EXCLUDED from confirmed zap totals.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};

use dioxus::prelude::ReadableExt;
use futures::stream::{self, StreamExt};
use lru::LruCache;
use nostr::event::{Event, EventId, Kind};
use nostrblue_protocol::nips::nip_bc::{
    self, derive_nostr_taproot_script_pubkey, parse_onchain_zap_event, validate_not_self_zap,
    OnchainZapReceipt, KIND_ONCHAIN_ZAP,
};

use crate::platform::http::{http_client, read_response_bytes_bounded, send_with_timeout};
use crate::platform::timestamp::now_secs;

/// Default clearnet Esplora REST base URL used ONLY when the user opts in to
/// on-chain zap verification and has not configured a custom Esplora endpoint.
pub const DEFAULT_ESPLORA_ENDPOINT: &str = "https://mempool.space/api";

/// Bounded LRU capacity for cached Esplora transaction payloads.
const TX_CACHE_CAPACITY: usize = 512;
/// Bounded LRU capacity for cached Esplora tip heights per endpoint.
const TIP_CACHE_CAPACITY: usize = 16;
/// TTL for unconfirmed (`Pending`) transactions before re-querying Esplora.
const PENDING_CACHE_TTL_SECS: u64 = 60;
/// TTL for mined (`Confirmed`) transactions before re-querying Esplora.
const CONFIRMED_CACHE_TTL_SECS: u64 = 3_600;
/// TTL for cached tip height per Esplora endpoint.
const TIP_HEIGHT_CACHE_TTL_SECS: u64 = 30;
/// Hard byte ceiling on Esplora `/tx/{txid}` JSON payloads (2 MiB).
const MAX_ESPLORA_TX_BYTES: usize = 2 * 1024 * 1024;
/// Hard byte ceiling on Esplora `/blocks/tip/height` plain-text responses.
const MAX_ESPLORA_TIP_BYTES: usize = 64;
/// Maximum unique uncached transactions fetched per aggregation batch.
const MAX_BATCH_TX_FETCHES: usize = 32;
/// Maximum concurrent Esplora HTTP requests per batch.
const BATCH_FETCH_CONCURRENCY: usize = 4;

/// Verification status of a NIP-BC `kind:8333` on-chain Bitcoin zap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OnchainZapStatus {
    /// Transaction is observed in the mempool (`status.confirmed == false`).
    /// Excluded from confirmed zap totals; may be surfaced as an unconfirmed badge.
    Pending { amount_sats: u64 },
    /// Transaction is mined in a block (`status.confirmed == true`).
    Confirmed {
        amount_sats: u64,
        confirmations: u64,
        block_height: u64,
    },
}

impl OnchainZapStatus {
    /// Confirmed satoshis eligible for zap totals and summaries (`None` for `Pending`).
    pub fn confirmed_sats(&self) -> Option<u64> {
        match self {
            Self::Confirmed { amount_sats, .. } => Some(*amount_sats),
            Self::Pending { .. } => None,
        }
    }

    /// Returns `true` strictly when the transaction is confirmed in a block.
    pub fn is_confirmed(&self) -> bool {
        matches!(self, Self::Confirmed { .. })
    }
}

/// Esplora-verified NIP-BC `kind:8333` on-chain zap record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedOnchainZap {
    pub event_id: String,
    pub txid: String,
    /// Matched recipient NIP-BC Taproot `(vout_index, value_sats)` outputs in `txid`,
    /// used for strict global `(txid, vout)` deduplication across notes.
    pub matched_vouts: Vec<(u32, u64)>,
    pub sender_pubkey: String,
    pub recipient_pubkey: String,
    pub target_event_id: Option<String>,
    pub target_coordinate: Option<String>,
    pub comment: String,
    pub created_at: u64,
    pub status: OnchainZapStatus,
}

#[derive(Clone)]
struct CachedEsploraTx {
    tx_json: serde_json::Value,
    confirmed: bool,
    fetched_at_secs: u64,
}

impl CachedEsploraTx {
    fn is_fresh(&self, now: u64) -> bool {
        let ttl = if self.confirmed {
            CONFIRMED_CACHE_TTL_SECS
        } else {
            PENDING_CACHE_TTL_SECS
        };
        now.saturating_sub(self.fetched_at_secs) < ttl
    }
}

static ESPLORA_TX_CACHE: LazyLock<Mutex<LruCache<(String, String), CachedEsploraTx>>> =
    LazyLock::new(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(TX_CACHE_CAPACITY).expect("non-zero cache capacity"),
        ))
    });

static ESPLORA_TIP_CACHE: LazyLock<Mutex<LruCache<String, (u64, u64)>>> = LazyLock::new(|| {
    Mutex::new(LruCache::new(
        NonZeroUsize::new(TIP_CACHE_CAPACITY).expect("non-zero tip cache capacity"),
    ))
});

/// Returns `true` iff the user has explicitly opted in to on-chain NIP-BC zap verification.
pub fn is_onchain_zap_verification_enabled() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    crate::stores::settings_store::SETTINGS
        .peek()
        .payments
        .enable_onchain_zap_verification
}

/// Resolve the Esplora REST base URL from settings without clearnet fallback.
///
/// - When `configured` is `Some(raw)` and non-blank, validates it starts with `https://`
///   or `http://` (supporting `.onion` / localhost self-hosted Esplora instances) and
///   strips trailing slashes. An invalid custom endpoint fails closed — it NEVER falls
///   back to clearnet [`DEFAULT_ESPLORA_ENDPOINT`].
/// - When `configured` is `None` or blank, returns [`DEFAULT_ESPLORA_ENDPOINT`].
pub fn resolve_esplora_endpoint(configured: Option<&str>) -> Result<String, String> {
    match configured.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => {
            let trimmed = custom.trim_end_matches('/');
            if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
                return Err(
                    "Invalid custom Esplora endpoint: must start with https:// or http://"
                        .to_string(),
                );
            }
            if trimmed.len() <= "http://".len() || trimmed.bytes().any(|b| b.is_ascii_whitespace())
            {
                return Err("Invalid custom Esplora endpoint URL".to_string());
            }
            Ok(trimmed.to_string())
        }
        None => Ok(DEFAULT_ESPLORA_ENDPOINT.to_string()),
    }
}

/// Read the active Esplora REST base URL from `SETTINGS` without holding a signal guard.
pub fn active_esplora_endpoint() -> Result<String, String> {
    let configured = if dioxus::core::Runtime::try_current().is_some() {
        crate::stores::settings_store::SETTINGS
            .peek()
            .payments
            .esplora_endpoint
            .clone()
    } else {
        None
    };
    resolve_esplora_endpoint(configured.as_deref())
}

/// Canonical global `(txid, vout)` outpoint deduplication key for on-chain BTC zaps.
///
/// Strictly omits `target_key` so a single confirmed Bitcoin output can never be
/// replayed across multiple notes to inflate totals (matching `BchTipAccumulator`).
pub fn onchain_zap_outpoint_key(txid: &str, vout: u32) -> (String, u32) {
    (txid.trim().to_ascii_lowercase(), vout)
}

/// Filter to strictly confirmed on-chain zaps and deduplicate globally by `(txid, vout)`
/// across notes, selecting the canonical winner deterministically by earliest `created_at`
/// (tie-broken by lexicographically lowest `event_id`).
///
/// Unconfirmed (`Pending`) zaps are always excluded.
#[cfg(test)]
pub fn dedup_confirmed_onchain_zaps(zaps: &[VerifiedOnchainZap]) -> Vec<VerifiedOnchainZap> {
    use nostrblue_protocol::CompactSortExt;

    let mut confirmed: Vec<VerifiedOnchainZap> = zaps
        .iter()
        .filter(|z| z.status.is_confirmed())
        .cloned()
        .collect();
    confirmed.sort_compact_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.event_id.cmp(&b.event_id))
    });

    let mut seen_outpoints: HashSet<(String, u32)> = HashSet::new();
    let mut out = Vec::new();
    for zap in confirmed {
        let mut claimed_sats = 0u64;
        for &(vout, sats) in &zap.matched_vouts {
            if seen_outpoints.insert(onchain_zap_outpoint_key(&zap.txid, vout)) {
                claimed_sats = claimed_sats.saturating_add(sats);
            }
        }
        if claimed_sats > 0 {
            out.push(zap);
        }
    }
    out
}

/// Pure verification of an Esplora `/tx/{txid}` JSON object against a parsed
/// [`OnchainZapReceipt`].
///
/// Enforces:
/// 1. Self-zap rejection (`sender_pubkey != recipient_pubkey`).
/// 2. Returned JSON `txid` matches `receipt.txid` (case-insensitive 64-hex).
/// 3. Derives deterministic NIP-BC Taproot scripts (`OP_1 <tweak(pk)>`) for both
///    recipient and sender.
/// 4. Sums all `vout` values whose `scriptpubkey` hex matches `recipient_script`
///    and strictly does NOT match `sender_script`.
/// 5. Rejects (`Err`) when total matching output value is `0`.
/// 6. Classifies `status.confirmed == true` as [`OnchainZapStatus::Confirmed`] with
///    confirmation depth `tip.saturating_sub(block_height).saturating_add(1)`, and
///    `status.confirmed == false` as [`OnchainZapStatus::Pending`].
pub fn verify_esplora_tx_json(
    receipt: &OnchainZapReceipt,
    tx_json: &serde_json::Value,
    tip_height: Option<u64>,
) -> Result<VerifiedOnchainZap, String> {
    validate_not_self_zap(&receipt.sender_pubkey, &receipt.recipient_pubkey)?;

    let expected_txid = receipt.txid.trim().to_ascii_lowercase();
    if expected_txid.len() != 64 || !expected_txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid 64-hex txid in on-chain zap receipt".to_string());
    }

    let returned_txid = tx_json
        .get("txid")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .ok_or_else(|| "Esplora tx JSON missing 'txid' field".to_string())?;
    if returned_txid.len() != 64 || !returned_txid.eq_ignore_ascii_case(&expected_txid) {
        return Err(format!(
            "Esplora txid mismatch: expected {expected_txid}, got {returned_txid}"
        ));
    }

    let recipient_script = derive_nostr_taproot_script_pubkey(&receipt.recipient_pubkey)?;
    let sender_script = derive_nostr_taproot_script_pubkey(&receipt.sender_pubkey)?;
    let recipient_script_hex = hex::encode(recipient_script);
    let sender_script_hex = hex::encode(sender_script);
    if recipient_script_hex == sender_script_hex {
        return Err("Self-zap rejected: sender and recipient scripts match".to_string());
    }

    let vouts = tx_json
        .get("vout")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Esplora tx JSON missing 'vout' array".to_string())?;

    let mut total_sats: u64 = 0;
    let mut matched_vouts: Vec<(u32, u64)> = Vec::new();
    for (idx, vout) in vouts.iter().enumerate() {
        let Ok(vout_idx) = u32::try_from(idx) else {
            break;
        };
        let Some(spk) = vout.get("scriptpubkey").and_then(|v| v.as_str()) else {
            continue;
        };
        let spk_trimmed = spk.trim();
        if spk_trimmed.eq_ignore_ascii_case(&sender_script_hex) {
            continue;
        }
        if spk_trimmed.eq_ignore_ascii_case(&recipient_script_hex)
            && let Some(val) = vout.get("value").and_then(|v| v.as_u64())
            && val > 0
        {
            total_sats = total_sats.saturating_add(val);
            matched_vouts.push((vout_idx, val));
        }
    }

    if total_sats == 0 || matched_vouts.is_empty() {
        return Err(
            "Rejected: transaction contains no positive output paying recipient NIP-BC Taproot script"
                .to_string(),
        );
    }

    let status_obj = tx_json.get("status");
    let confirmed = status_obj
        .and_then(|s| s.get("confirmed"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let status = if confirmed {
        let block_height = status_obj
            .and_then(|s| s.get("block_height"))
            .and_then(|v| v.as_u64())
            .ok_or_else(|| "Confirmed Esplora transaction missing 'block_height'".to_string())?;
        let confirmations = tip_height
            .unwrap_or(block_height)
            .saturating_sub(block_height)
            .saturating_add(1);
        OnchainZapStatus::Confirmed {
            amount_sats: total_sats,
            confirmations,
            block_height,
        }
    } else {
        OnchainZapStatus::Pending {
            amount_sats: total_sats,
        }
    };

    Ok(VerifiedOnchainZap {
        event_id: receipt.event_id.clone(),
        txid: expected_txid,
        matched_vouts,
        sender_pubkey: receipt.sender_pubkey.to_ascii_lowercase(),
        recipient_pubkey: receipt.recipient_pubkey.to_ascii_lowercase(),
        target_event_id: receipt.target_event_id.clone(),
        target_coordinate: receipt.target_coordinate.clone(),
        comment: receipt.comment.clone(),
        created_at: receipt.created_at,
        status,
    })
}

fn get_cached_tx(endpoint: &str, txid_lower: &str, now: u64) -> Option<serde_json::Value> {
    let mut cache = ESPLORA_TX_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let key = (endpoint.to_string(), txid_lower.to_string());
    if let Some(entry) = cache.get(&key) {
        if entry.is_fresh(now) {
            return Some(entry.tx_json.clone());
        }
        cache.pop(&key);
    }
    None
}

fn put_cached_tx(endpoint: &str, txid_lower: &str, tx_json: serde_json::Value, now: u64) {
    let confirmed = tx_json
        .get("status")
        .and_then(|s| s.get("confirmed"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut cache = ESPLORA_TX_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache.put(
        (endpoint.to_string(), txid_lower.to_string()),
        CachedEsploraTx {
            tx_json,
            confirmed,
            fetched_at_secs: now,
        },
    );
}

fn get_cached_tip_height(endpoint: &str, now: u64) -> Option<u64> {
    let mut cache = ESPLORA_TIP_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(&(height, fetched_at)) = cache.get(endpoint) {
        if now.saturating_sub(fetched_at) < TIP_HEIGHT_CACHE_TTL_SECS {
            return Some(height);
        }
        cache.pop(endpoint);
    }
    None
}

fn put_cached_tip_height(endpoint: &str, height: u64, now: u64) {
    let mut cache = ESPLORA_TIP_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache.put(endpoint.to_string(), (height, now));
}

async fn fetch_esplora_tip_height(endpoint: &str) -> Option<u64> {
    let now = now_secs();
    if let Some(cached) = get_cached_tip_height(endpoint, now) {
        return Some(cached);
    }
    let client = http_client().ok()?;
    let url = format!("{endpoint}/blocks/tip/height");
    let resp = send_with_timeout(client.get(&url), "fetch Esplora tip height")
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = read_response_bytes_bounded(resp, MAX_ESPLORA_TIP_BYTES)
        .await
        .ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let height = text.trim().parse::<u64>().ok()?;
    put_cached_tip_height(endpoint, height, now_secs());
    Some(height)
}

async fn fetch_esplora_tx(endpoint: &str, txid_lower: &str) -> Result<serde_json::Value, String> {
    let now = now_secs();
    if let Some(cached) = get_cached_tx(endpoint, txid_lower, now) {
        return Ok(cached);
    }
    let client = http_client()?;
    let url = format!("{endpoint}/tx/{txid_lower}");
    let resp = send_with_timeout(client.get(&url), "fetch Esplora transaction").await?;
    if !resp.status().is_success() {
        return Err(format!("Esplora HTTP {} for tx {txid_lower}", resp.status()));
    }
    let bytes = read_response_bytes_bounded(resp, MAX_ESPLORA_TX_BYTES).await?;
    let tx_json: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid Esplora JSON: {e}"))?;
    put_cached_tx(endpoint, txid_lower, tx_json.clone(), now_secs());
    Ok(tx_json)
}

/// Fail-closed Esplora verifier facade for NIP-BC `kind:8333` on-chain zaps.
pub struct OnchainZapVerifier;

impl OnchainZapVerifier {
    /// Non-blocking cache lookup + verification for a `kind:8333` event.
    ///
    /// Issues ZERO network requests and returns `None` when on-chain verification is
    /// disabled, the event is invalid, or the transaction is not currently cached.
    pub fn peek_verified(event: &Event) -> Option<VerifiedOnchainZap> {
        if !is_onchain_zap_verification_enabled() || event.kind != Kind::Custom(KIND_ONCHAIN_ZAP) {
            return None;
        }
        let endpoint = active_esplora_endpoint().ok()?;
        let receipt = parse_onchain_zap_event(event).ok()?;
        let now = now_secs();
        let tx_json = get_cached_tx(&endpoint, &receipt.txid, now)?;
        let tip = get_cached_tip_height(&endpoint, now);
        verify_esplora_tx_json(&receipt, &tx_json, tip).ok()
    }

    /// Verify a single `kind:8333` event against the configured Esplora endpoint.
    ///
    /// Fails closed when `settings.payments.enable_onchain_zap_verification` is `false`.
    pub async fn verify_event(event: &Event) -> Result<VerifiedOnchainZap, String> {
        if !is_onchain_zap_verification_enabled() {
            return Err("On-chain BTC zap verification is disabled in settings".to_string());
        }
        let endpoint = active_esplora_endpoint()?;
        let receipt = parse_onchain_zap_event(event)?;
        let tx_json = fetch_esplora_tx(&endpoint, &receipt.txid).await?;
        let is_confirmed = tx_json
            .get("status")
            .and_then(|s| s.get("confirmed"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let tip = if is_confirmed {
            fetch_esplora_tip_height(&endpoint).await
        } else {
            None
        };
        verify_esplora_tx_json(&receipt, &tx_json, tip)
    }

    /// Verify all `kind:8333` events in `events` with bounded Esplora concurrency.
    ///
    /// Returns an empty map immediately (with zero network traffic) when on-chain
    /// zap verification is disabled.
    pub async fn verify_events_batch(events: &[Event]) -> HashMap<EventId, VerifiedOnchainZap> {
        let mut verified = HashMap::new();
        if !is_onchain_zap_verification_enabled() {
            return verified;
        }
        let Ok(endpoint) = active_esplora_endpoint() else {
            return verified;
        };

        let mut parsed_receipts: Vec<(EventId, OnchainZapReceipt)> = Vec::new();
        for ev in events {
            if ev.kind != Kind::Custom(KIND_ONCHAIN_ZAP) {
                continue;
            }
            if let Ok(receipt) = parse_onchain_zap_event(ev) {
                parsed_receipts.push((ev.id, receipt));
            }
        }
        if parsed_receipts.is_empty() {
            return verified;
        }

        let now = now_secs();
        let mut tx_jsons: HashMap<String, serde_json::Value> = HashMap::new();
        let mut uncached_txids: Vec<String> = Vec::new();
        let mut queued: HashSet<String> = HashSet::new();

        for (_, receipt) in &parsed_receipts {
            if tx_jsons.contains_key(&receipt.txid) || queued.contains(&receipt.txid) {
                continue;
            }
            if let Some(cached) = get_cached_tx(&endpoint, &receipt.txid, now) {
                tx_jsons.insert(receipt.txid.clone(), cached);
            } else if uncached_txids.len() < MAX_BATCH_TX_FETCHES {
                queued.insert(receipt.txid.clone());
                uncached_txids.push(receipt.txid.clone());
            }
        }

        if !uncached_txids.is_empty() {
            let endpoint_ref = endpoint.as_str();
            let fetched: Vec<(String, Result<serde_json::Value, String>)> =
                stream::iter(uncached_txids.into_iter().map(|txid| async move {
                    let res = fetch_esplora_tx(endpoint_ref, &txid).await;
                    (txid, res)
                }))
                .buffer_unordered(BATCH_FETCH_CONCURRENCY)
                .collect()
                .await;

            for (txid, res) in fetched {
                if let Ok(json) = res {
                    tx_jsons.insert(txid, json);
                }
            }
        }

        let any_confirmed = tx_jsons.values().any(|v| {
            v.get("status")
                .and_then(|s| s.get("confirmed"))
                .and_then(|b| b.as_bool())
                .unwrap_or(false)
        });
        let tip_height = if any_confirmed {
            fetch_esplora_tip_height(&endpoint).await
        } else {
            None
        };

        for (event_id, receipt) in parsed_receipts {
            let Some(tx_json) = tx_jsons.get(&receipt.txid) else {
                continue;
            };
            if let Ok(v) = verify_esplora_tx_json(&receipt, tx_json, tip_height) {
                verified.insert(event_id, v);
            }
        }

        verified
    }
}

/// Check if an event is a structurally valid `kind:8333` event (ignoring Esplora state).
#[allow(dead_code)]
pub fn is_valid_onchain_zap_structure(event: &Event) -> bool {
    event.kind == Kind::Custom(KIND_ONCHAIN_ZAP) && nip_bc::parse_onchain_zap_event(event).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::key::Keys;
    use nostrblue_protocol::nips::nip_bc::{build_onchain_zap_event_builder, OnchainZapParams};

    fn make_receipt(
        sender: &Keys,
        recipient: &Keys,
        txid: &str,
        target_event_id: Option<&str>,
    ) -> OnchainZapReceipt {
        let recipient_hex = recipient.public_key().to_hex();
        let ev = build_onchain_zap_event_builder(&OnchainZapParams {
            recipient_pubkey: &recipient_hex,
            txid,
            amount_sats: 50_000,
            target_event_id,
            target_relay_hint: None,
            target_coordinate: None,
            comment: "Great post!",
            block_height: None,
            spv_block_hash: None,
            spv_proof_hex: None,
        })
        .expect("build kind:8333")
        .finalize(sender)
        .expect("sign kind:8333");
        parse_onchain_zap_event(&ev).expect("parse kind:8333")
    }

    fn script_hex(keys: &Keys) -> String {
        hex::encode(
            derive_nostr_taproot_script_pubkey(&keys.public_key().to_hex())
                .expect("derive taproot script"),
        )
    }

    #[test]
    fn verifies_confirmed_tx_sums_matching_outputs_and_computes_confirmations() {
        let sender = Keys::generate();
        let recipient = Keys::generate();
        let txid = "a".repeat(64);
        let receipt = make_receipt(&sender, &recipient, &txid, Some(&"1".repeat(64)));

        let recipient_spk = script_hex(&recipient);
        let sender_spk = script_hex(&sender);

        let tx_json = serde_json::json!({
            "txid": txid,
            "vout": [
                { "scriptpubkey": recipient_spk, "value": 21_000 },
                { "scriptpubkey": sender_spk, "value": 90_000 },
                { "scriptpubkey": recipient_spk.to_ascii_uppercase(), "value": 4_000 },
                { "scriptpubkey": "0014deadbeefdeadbeefdeadbeefdeadbeefdeadbeef", "value": 5_000 }
            ],
            "status": {
                "confirmed": true,
                "block_height": 880_000
            }
        });

        let verified = verify_esplora_tx_json(&receipt, &tx_json, Some(880_005))
            .expect("must verify confirmed tx");
        assert_eq!(verified.txid, txid);
        assert_eq!(verified.sender_pubkey, sender.public_key().to_hex());
        assert_eq!(verified.recipient_pubkey, recipient.public_key().to_hex());
        assert_eq!(
            verified.status,
            OnchainZapStatus::Confirmed {
                amount_sats: 25_000,
                confirmations: 6,
                block_height: 880_000,
            }
        );
        assert_eq!(verified.status.confirmed_sats(), Some(25_000));
        assert!(verified.status.is_confirmed());
    }

    #[test]
    fn pending_zero_conf_tx_is_distinguished_and_excluded_from_confirmed_totals() {
        let sender = Keys::generate();
        let recipient = Keys::generate();
        let txid = "b".repeat(64);
        let receipt = make_receipt(&sender, &recipient, &txid, Some(&"2".repeat(64)));

        let tx_json = serde_json::json!({
            "txid": txid,
            "vout": [
                { "scriptpubkey": script_hex(&recipient), "value": 10_000 }
            ],
            "status": {
                "confirmed": false
            }
        });

        let verified =
            verify_esplora_tx_json(&receipt, &tx_json, Some(880_010)).expect("pending tx parses");
        assert_eq!(
            verified.status,
            OnchainZapStatus::Pending { amount_sats: 10_000 }
        );
        assert_eq!(verified.status.confirmed_sats(), None);
        assert!(!verified.status.is_confirmed());
        assert!(dedup_confirmed_onchain_zaps(&[verified]).is_empty());
    }

    #[test]
    fn excludes_sender_outputs_and_rejects_zero_matching_recipient_outputs() {
        let sender = Keys::generate();
        let recipient = Keys::generate();
        let bystander = Keys::generate();
        let txid = "c".repeat(64);
        let receipt = make_receipt(&sender, &recipient, &txid, None);

        // Transaction pays ONLY sender's own change script and a bystander: must reject.
        let tx_sender_only = serde_json::json!({
            "txid": txid,
            "vout": [
                { "scriptpubkey": script_hex(&sender), "value": 50_000 },
                { "scriptpubkey": script_hex(&bystander), "value": 10_000 }
            ],
            "status": { "confirmed": true, "block_height": 880_000 }
        });
        assert!(verify_esplora_tx_json(&receipt, &tx_sender_only, Some(880_001)).is_err());

        // Zero-value output matching recipient script must also reject.
        let tx_zero_val = serde_json::json!({
            "txid": txid,
            "vout": [
                { "scriptpubkey": script_hex(&recipient), "value": 0 }
            ],
            "status": { "confirmed": true, "block_height": 880_000 }
        });
        assert!(verify_esplora_tx_json(&receipt, &tx_zero_val, Some(880_001)).is_err());
    }

    #[test]
    fn rejects_self_zap_and_txid_mismatch() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let txid = "d".repeat(64);

        // Direct self-zap receipt fails closed in verify_esplora_tx_json.
        let self_receipt = OnchainZapReceipt {
            event_id: "e".repeat(64),
            sender_pubkey: alice.public_key().to_hex(),
            recipient_pubkey: alice.public_key().to_hex(),
            txid: txid.clone(),
            amount_sats: Some(1_000),
            target_event_id: None,
            target_coordinate: None,
            block_height: None,
            spv_block_hash: None,
            spv_proof_hex: None,
            comment: String::new(),
            created_at: 1_700_000_000,
        };
        let tx_json = serde_json::json!({
            "txid": txid,
            "vout": [
                { "scriptpubkey": script_hex(&alice), "value": 1_000 }
            ],
            "status": { "confirmed": true, "block_height": 880_000 }
        });
        assert!(verify_esplora_tx_json(&self_receipt, &tx_json, Some(880_001)).is_err());

        // Mismatched txid in Esplora JSON must fail closed.
        let valid_receipt = make_receipt(&alice, &bob, &txid, None);
        let mismatched_json = serde_json::json!({
            "txid": "f".repeat(64),
            "vout": [
                { "scriptpubkey": script_hex(&bob), "value": 10_000 }
            ],
            "status": { "confirmed": true, "block_height": 880_000 }
        });
        assert!(verify_esplora_tx_json(&valid_receipt, &mismatched_json, Some(880_001)).is_err());
    }

    #[test]
    fn deduplicates_confirmed_zaps_globally_by_txid_and_vout_across_notes() {
        let sender = Keys::generate();
        let recipient_a = Keys::generate();
        let recipient_b = Keys::generate();
        let txid = "9".repeat(64);
        let target_a = "1".repeat(64);
        let target_b = "2".repeat(64);

        let mut r1 = make_receipt(&sender, &recipient_a, &txid, Some(&target_a));
        r1.created_at = 1_700_000_010;
        let mut r1_dup = make_receipt(&sender, &recipient_a, &txid, Some(&target_a));
        r1_dup.created_at = 1_700_000_020;
        // Cross-note replay of the SAME txid/vout=0 to the SAME recipient on a DIFFERENT note:
        let mut r2_replay = make_receipt(&sender, &recipient_a, &txid, Some(&target_b));
        r2_replay.created_at = 1_700_000_030;
        // Distinct output (vout=1) in the same batched tx paying recipient_b on target_b:
        let mut r3_distinct_vout = make_receipt(&sender, &recipient_b, &txid, Some(&target_b));
        r3_distinct_vout.created_at = 1_700_000_040;

        let tx_confirmed = serde_json::json!({
            "txid": txid,
            "vout": [
                { "scriptpubkey": script_hex(&recipient_a), "value": 15_000 },
                { "scriptpubkey": script_hex(&recipient_b), "value": 25_000 }
            ],
            "status": { "confirmed": true, "block_height": 880_000 }
        });
        let tx_pending = serde_json::json!({
            "txid": txid,
            "vout": [{ "scriptpubkey": script_hex(&recipient_a), "value": 15_000 }],
            "status": { "confirmed": false }
        });

        let v1 = verify_esplora_tx_json(&r1, &tx_confirmed, Some(880_002)).unwrap();
        assert_eq!(v1.matched_vouts, vec![(0, 15_000)]);
        let v1_dup = verify_esplora_tx_json(&r1_dup, &tx_confirmed, Some(880_002)).unwrap();
        let v2_replay = verify_esplora_tx_json(&r2_replay, &tx_confirmed, Some(880_002)).unwrap();
        let v3_distinct =
            verify_esplora_tx_json(&r3_distinct_vout, &tx_confirmed, Some(880_002)).unwrap();
        assert_eq!(v3_distinct.matched_vouts, vec![(1, 25_000)]);
        let v_pending = verify_esplora_tx_json(&r1, &tx_pending, Some(880_002)).unwrap();

        // Pass in reverse order to also verify canonical earliest-created_at winner selection.
        let deduped = dedup_confirmed_onchain_zaps(&[
            v_pending,
            v2_replay,
            v1_dup,
            v1,
            v3_distinct,
        ]);
        assert_eq!(
            deduped.len(),
            2,
            "replaying (txid, vout=0) across target_a and target_b must count strictly once, while distinct (txid, vout=1) counts separately"
        );
        assert_eq!(deduped[0].target_event_id.as_deref(), Some(target_a.as_str()));
        assert_eq!(deduped[0].matched_vouts, vec![(0, 15_000)]);
        assert_eq!(deduped[1].target_event_id.as_deref(), Some(target_b.as_str()));
        assert_eq!(deduped[1].matched_vouts, vec![(1, 25_000)]);
    }

    #[test]
    fn resolves_custom_esplora_endpoint_without_clearnet_fallback() {
        assert_eq!(
            resolve_esplora_endpoint(None).unwrap(),
            DEFAULT_ESPLORA_ENDPOINT
        );
        assert_eq!(
            resolve_esplora_endpoint(Some("   ")).unwrap(),
            DEFAULT_ESPLORA_ENDPOINT
        );
        assert_eq!(
            resolve_esplora_endpoint(Some("http://myesplora.onion/api/")).unwrap(),
            "http://myesplora.onion/api"
        );
        assert_eq!(
            resolve_esplora_endpoint(Some("https://esplora.example.com/api///")).unwrap(),
            "https://esplora.example.com/api"
        );
        // Invalid custom endpoint must fail closed, never falling back to clearnet mempool.space.
        assert!(resolve_esplora_endpoint(Some("ftp://evil.example/api")).is_err());
        assert!(resolve_esplora_endpoint(Some("not-a-url")).is_err());
        assert!(resolve_esplora_endpoint(Some("https://bad host/api")).is_err());
    }
}
