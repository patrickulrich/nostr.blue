//! Native Mostro Cashu 2-of-3 Escrow lifecycle (`mostro v0.20.5` Tracks A–D).
//!
//! Play Store compliance: all `cdk` wallet operations are strictly gated behind
//! `#[cfg(feature = "cashu")]`. Non-`cashu` builds (`playstore`) retain pure
//! wire helpers, manual 2-of-3 token submission, and P2P signature parsing.

use super::client::{resolve_effective_pow_for_action_from_sender, send_mostro_message};
use super::flow;
use super::keys;
use super::node_config::{self, MostroNodeConfig};
use super::trade_store::{self, Trade};
use mostro_core::prelude::{CashuLockProof, CashuProofSignature};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// P2P peer-chat marker prefix for Track B/C Cashu release/refund bundles
/// (sent strictly peer-to-peer over NIP-44 trade chat — never via Mostro).
pub const CASHU_PEER_BUNDLE_PREFIX: &str = "mostro-cashu-escrow-bundle:";

/// Default locktime floor in days when a Cashu daemon doesn't advertise one
/// (matches `mostrod v0.20.5` default `cashu_escrow_locktime_days = 15`).
const DEFAULT_LOCKTIME_DAYS: u64 = 15;

/// Extra safety buffer (1 hour) added above `cashu_escrow_locktime_days` so
/// clock skew or relay latency never trips the daemon's minimum locktime check.
#[cfg(feature = "cashu")]
const LOCKTIME_BUFFER_SECS: u64 = 3_600;

/// Peer-to-peer Cashu release/refund bundle exchanged over NIP-44 trade chat
/// (Track B happy-path release or Track C cooperative cancel refund).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CashuPeerEscrowBundle {
    /// Escrowed 2-of-3 Cashu token string (`cashuB...` / `cashuA...`).
    pub token: String,
    /// Optional mint URL hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mint_url: Option<String>,
    /// Counterparty's `SIG_INPUTS` Schnorr signatures (one per proof secret).
    pub signatures: Vec<CashuProofSignature>,
}

/// True if `trade` is a Cashu 2-of-3 escrow trade (either explicitly carrying a
/// `cashu_mint_url` / `cashu_pm_signatures` or running on a Cashu-mode daemon).
pub fn is_cashu_trade(trade: &Trade, node: Option<&MostroNodeConfig>) -> bool {
    trade.cashu_mint_url.is_some()
        || !trade.cashu_pm_signatures.is_empty()
        || node.is_some_and(MostroNodeConfig::is_cashu_escrow)
}

/// Deserialize stored daemon `P_M` signatures (`Action::CashuPmSignature`) from `Trade`.
/// Accepts both single-object JSON entries and JSON-array entries.
pub fn parse_stored_pm_signatures(trade: &Trade) -> Vec<CashuProofSignature> {
    let mut out = Vec::new();
    for json in &trade.cashu_pm_signatures {
        if let Ok(single) = serde_json::from_str::<CashuProofSignature>(json) {
            out.push(single);
        } else if let Ok(batch) = serde_json::from_str::<Vec<CashuProofSignature>>(json) {
            out.extend(batch);
        }
    }
    out
}

/// Format a [`CashuPeerEscrowBundle`] for NIP-44 peer trade chat transmission.
pub fn format_peer_escrow_bundle(bundle: &CashuPeerEscrowBundle) -> Result<String, String> {
    let json = serde_json::to_string(bundle)
        .map_err(|e| format!("Failed to serialize Cashu escrow bundle: {e}"))?;
    Ok(format!("{CASHU_PEER_BUNDLE_PREFIX}{json}"))
}

/// Extract a [`CashuPeerEscrowBundle`] from a peer chat message if present.
pub fn extract_peer_escrow_bundle(text: &str) -> Option<CashuPeerEscrowBundle> {
    let idx = text.find(CASHU_PEER_BUNDLE_PREFIX)?;
    let raw = text[idx + CASHU_PEER_BUNDLE_PREFIX.len()..].trim();
    serde_json::from_str::<CashuPeerEscrowBundle>(raw).ok()
}

/// Convert a 64-char hex Nostr x-only public key into the canonical 66-char
/// lowercase even-Y compressed Cashu P2PK key (`02 || xonly_hex`).
fn xonly_hex_to_even_compressed(xonly_hex: &str) -> Result<String, String> {
    let lower = xonly_hex.trim().to_ascii_lowercase();
    if lower.len() != 64 || !lower.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "Expected 64-char x-only hex pubkey, got {} chars.",
            lower.len()
        ));
    }
    let compressed = format!("02{lower}");
    if !nostrblue_protocol::cashu_types::is_valid_compressed_secp256k1_pubkey_hex(&compressed) {
        return Err("Invalid secp256k1 x-only public key for Cashu escrow.".to_string());
    }
    Ok(compressed)
}

/// Standard NUT-11 tag keys that MUST NOT appear more than once on any proof
/// secret (NUT-11 marks duplicates malformed).
fn is_standard_nut11_tag(key: &str) -> bool {
    matches!(
        key,
        "pubkeys" | "refund" | "locktime" | "n_sigs" | "n_sigs_refund" | "sigflag"
    )
}

/// Decode `token` offline and verify explicit `Sat` unit, non-empty proofs, and
/// exact match against `expected_sats` when `expected_sats > 0`.
pub fn validate_escrow_token_exact_amount(token: &str, expected_sats: u64) -> Result<u64, String> {
    let decoded = nostrblue_protocol::cashu_types::decode_cashu_token_offline(token.trim())
        .map_err(|e| format!("Invalid Cashu escrow token: {e}"))?;
    if decoded.secrets.is_empty() {
        return Err("Cashu escrow token contains no proofs.".to_string());
    }
    if decoded.explicit_unit != Some(nostrblue_protocol::cashu_types::CashuCurrencyUnit::Sat) {
        return Err(format!(
            "Cashu escrow token must explicitly use unit 'sat' (got {:?}).",
            decoded.explicit_unit
        ));
    }
    if expected_sats > 0 && decoded.total_amount != expected_sats {
        return Err(format!(
            "Cashu escrow token amount ({} sats) does not match order amount ({expected_sats} sats). Mostro requires the locked 2-of-3 token to equal the exact order amount.",
            decoded.total_amount
        ));
    }
    Ok(decoded.total_amount)
}

/// Offline fail-closed validation of a 2-of-3 Cashu escrow token prior to
/// buyer/seller sweep (`P1-21`).
///
/// Enforces:
/// - Explicit `Sat` currency unit (rejects absent, `msat`, `usd`, etc.).
/// - Canonical normalized `mint_url` matching the trade's authorized mint.
/// - Exact `expected_sats` match when known (`Some(s)` with `s > 0`).
pub fn validate_escrow_sweep_token_offline(
    token: &str,
    expected_mint_url: Option<&str>,
    expected_sats: Option<u64>,
) -> Result<(String, u64), String> {
    let raw_expected_mint = expected_mint_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "Authorized trade Cashu mint URL is required before sweeping an escrow token."
                .to_string()
        })?;
    let expected_mint =
        nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(raw_expected_mint)?;
    let decoded = nostrblue_protocol::cashu_types::decode_cashu_token_offline(token.trim())
        .map_err(|e| format!("Invalid Cashu escrow token: {e}"))?;
    if decoded.secrets.is_empty() {
        return Err("Cashu escrow token contains no proofs.".to_string());
    }
    if decoded.explicit_unit != Some(nostrblue_protocol::cashu_types::CashuCurrencyUnit::Sat) {
        return Err(format!(
            "Cashu escrow token must explicitly use unit 'sat' (got {:?}).",
            decoded.explicit_unit
        ));
    }
    let decoded_mint =
        nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(&decoded.mint_url)?;
    if decoded_mint != expected_mint {
        return Err(format!(
            "Cashu escrow token mint '{decoded_mint}' does not match trade mint '{expected_mint}'."
        ));
    }
    if let Some(expected) = expected_sats
        && expected > 0
        && decoded.total_amount != expected
    {
        return Err(format!(
            "Cashu escrow token amount ({} sats) does not match trade amount ({expected} sats).",
            decoded.total_amount
        ));
    }
    Ok((expected_mint, decoded.total_amount))
}

/// Full offline seller-submit validation for Track A 2-of-3 Cashu escrow tokens (`P1-21`).
///
/// Validates strictly offline BEFORE persisting `trade.cashu_escrow_token` or
/// `trade.cashu_mint_url`:
/// 1. Explicit `Sat` currency unit (rejects absent, `msat`, `usd`, etc.).
/// 2. Canonical normalized `mint_url` binding (rejects credentials, query,
///    fragment, `>512` bytes, token-vs-submitted mismatch, and mismatch against
///    an existing `trade.cashu_mint_url`).
/// 3. Exact satoshi amount matching `expected_sats` (when `> 0`).
/// 4. Offline NUT-11 2-of-3 spending-condition validation across EVERY proof:
///    - NUT-10 kind is `"P2PK"` (rejects `"HTLC"` and plain secrets)
///    - Zero duplicate standard NUT-11 tags (`refund`, `locktime`, `n_sigs`,
///      `n_sigs_refund`, `pubkeys`, `sigflag`)
///    - `sigflag` absent or `"SIG_INPUTS"` (rejects `"SIG_ALL"`)
///    - `n_sigs == 2`
///    - `{data} ∪ pubkeys == {02||P_B, 02||P_S, 02||P_M}` (3 distinct keys, no repeats)
///    - `refund == [02||P_S]`
///    - `n_sigs_refund` absent or `1`
///    - **Minimum** `locktime` across all proofs `>= min_locktime_secs`
#[allow(clippy::too_many_arguments)]
pub fn validate_escrow_token_for_submission(
    token: &str,
    submitted_mint_url: &str,
    existing_trade_mint_url: Option<&str>,
    expected_sats: u64,
    buyer_xonly_hex: &str,
    seller_xonly_hex: &str,
    mostro_xonly_hex: &str,
    min_locktime_secs: u64,
) -> Result<(String, u64), String> {
    use std::collections::HashSet;

    let canonical_mint =
        nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(submitted_mint_url)?;
    if let Some(existing) = existing_trade_mint_url.map(str::trim).filter(|s| !s.is_empty()) {
        let existing_canon =
            nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(existing)?;
        if existing_canon != canonical_mint {
            return Err(format!(
                "Submitted Cashu mint '{canonical_mint}' does not match trade's bound mint '{existing_canon}'."
            ));
        }
    }

    let decoded = nostrblue_protocol::cashu_types::decode_cashu_token_offline(token.trim())
        .map_err(|e| format!("Invalid Cashu escrow token: {e}"))?;
    if decoded.secrets.is_empty() {
        return Err("Cashu escrow token contains no proofs.".to_string());
    }
    if decoded.explicit_unit != Some(nostrblue_protocol::cashu_types::CashuCurrencyUnit::Sat) {
        return Err(format!(
            "Cashu escrow token must explicitly use unit 'sat' (got {:?}).",
            decoded.explicit_unit
        ));
    }
    let token_mint =
        nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(&decoded.mint_url)?;
    if token_mint != canonical_mint {
        return Err(format!(
            "Cashu escrow token mint '{token_mint}' does not match trade mint '{canonical_mint}'."
        ));
    }
    if expected_sats > 0 && decoded.total_amount != expected_sats {
        return Err(format!(
            "Cashu escrow token amount ({} sats) does not match order amount ({expected_sats} sats). Mostro requires the locked 2-of-3 token to equal the exact order amount.",
            decoded.total_amount
        ));
    }

    let p_b = xonly_hex_to_even_compressed(buyer_xonly_hex)?;
    let p_s = xonly_hex_to_even_compressed(seller_xonly_hex)?;
    let p_m = xonly_hex_to_even_compressed(mostro_xonly_hex)?;
    let expected_keys: HashSet<&str> = [p_b.as_str(), p_s.as_str(), p_m.as_str()]
        .into_iter()
        .collect();
    if expected_keys.len() != 3 {
        return Err("Buyer, seller, and Mostro trade pubkeys must be distinct.".to_string());
    }

    let mut min_locktime_observed: Option<u64> = None;
    for secret in &decoded.secrets {
        let json: serde_json::Value = serde_json::from_str(secret).map_err(|_| {
            "Cashu escrow proof secret is not a valid NUT-10 P2PK JSON secret.".to_string()
        })?;
        let arr = json.as_array().filter(|a| a.len() == 2).ok_or_else(|| {
            "Cashu escrow proof secret must be a 2-element NUT-10 array.".to_string()
        })?;
        let kind = arr[0]
            .as_str()
            .ok_or_else(|| "Cashu escrow proof secret missing NUT-10 kind.".to_string())?;
        if kind != "P2PK" {
            return Err(format!(
                "Cashu escrow spending condition kind '{kind}' is not P2PK."
            ));
        }
        let body = arr[1].as_object().ok_or_else(|| {
            "Cashu escrow NUT-10 secret payload must be a JSON object.".to_string()
        })?;
        let nonce = body
            .get("nonce")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Cashu escrow P2PK secret missing non-empty 'nonce'.".to_string())?;
        let _ = nonce;
        let data_raw = body
            .get("data")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .ok_or_else(|| "Cashu escrow P2PK secret missing 'data' pubkey.".to_string())?;
        if !nostrblue_protocol::cashu_types::is_valid_compressed_secp256k1_pubkey_hex(data_raw) {
            return Err(
                "Cashu escrow P2PK secret 'data' must be a valid 33-byte compressed pubkey."
                    .to_string(),
            );
        }
        let data_pk = data_raw.to_ascii_lowercase();
        let tags = body
            .get("tags")
            .and_then(|v| v.as_array())
            .ok_or_else(|| "Cashu escrow P2PK secret missing NUT-11 'tags' array.".to_string())?;

        let mut seen_standard: HashSet<&str> = HashSet::new();
        let mut extra_pubkeys: Vec<String> = Vec::new();
        let mut refund_keys: Option<Vec<String>> = None;
        let mut n_sigs: Option<u64> = None;
        let mut n_sigs_refund: Option<u64> = None;
        let mut locktime: Option<u64> = None;
        let mut sigflag: Option<String> = None;

        for tag in tags {
            let parts = tag.as_array().filter(|p| !p.is_empty()).ok_or_else(|| {
                "Cashu escrow P2PK secret contains a malformed empty tag.".to_string()
            })?;
            let key = parts[0].as_str().ok_or_else(|| {
                "Cashu escrow P2PK tag key must be a string.".to_string()
            })?;
            if is_standard_nut11_tag(key) && !seen_standard.insert(key) {
                return Err(format!(
                    "Duplicate standard NUT-11 '{key}' tag in Cashu escrow proof secret."
                ));
            }
            match key {
                "sigflag" => {
                    if parts.len() != 2 {
                        return Err("Malformed NUT-11 'sigflag' tag in escrow secret.".to_string());
                    }
                    let val = parts[1].as_str().ok_or_else(|| {
                        "NUT-11 'sigflag' tag value must be a string.".to_string()
                    })?;
                    sigflag = Some(val.trim().to_string());
                }
                "n_sigs" => {
                    if parts.len() != 2 {
                        return Err("Malformed NUT-11 'n_sigs' tag in escrow secret.".to_string());
                    }
                    let parsed = parts[1]
                        .as_str()
                        .and_then(|s| s.trim().parse::<u64>().ok())
                        .or_else(|| parts[1].as_u64())
                        .ok_or_else(|| "Invalid NUT-11 'n_sigs' tag value.".to_string())?;
                    n_sigs = Some(parsed);
                }
                "n_sigs_refund" => {
                    if parts.len() != 2 {
                        return Err(
                            "Malformed NUT-11 'n_sigs_refund' tag in escrow secret.".to_string()
                        );
                    }
                    let parsed = parts[1]
                        .as_str()
                        .and_then(|s| s.trim().parse::<u64>().ok())
                        .or_else(|| parts[1].as_u64())
                        .ok_or_else(|| "Invalid NUT-11 'n_sigs_refund' tag value.".to_string())?;
                    n_sigs_refund = Some(parsed);
                }
                "locktime" => {
                    if parts.len() != 2 {
                        return Err(
                            "Malformed NUT-11 'locktime' tag in escrow secret.".to_string()
                        );
                    }
                    let parsed = parts[1]
                        .as_str()
                        .and_then(|s| s.trim().parse::<u64>().ok())
                        .or_else(|| parts[1].as_u64())
                        .filter(|&v| v > 0)
                        .ok_or_else(|| "Invalid NUT-11 'locktime' tag value.".to_string())?;
                    locktime = Some(parsed);
                }
                "pubkeys" => {
                    if parts.len() < 2 {
                        return Err("Malformed empty NUT-11 'pubkeys' tag.".to_string());
                    }
                    for item in &parts[1..] {
                        let raw_pk = item
                            .as_str()
                            .map(str::trim)
                            .ok_or_else(|| "NUT-11 'pubkeys' entry must be a string.".to_string())?;
                        if !nostrblue_protocol::cashu_types::is_valid_compressed_secp256k1_pubkey_hex(
                            raw_pk,
                        ) {
                            return Err(
                                "NUT-11 'pubkeys' entry must be a valid 33-byte compressed pubkey."
                                    .to_string(),
                            );
                        }
                        extra_pubkeys.push(raw_pk.to_ascii_lowercase());
                    }
                }
                "refund" => {
                    if parts.len() < 2 {
                        return Err("Malformed empty NUT-11 'refund' tag.".to_string());
                    }
                    let mut rkeys = Vec::with_capacity(parts.len() - 1);
                    for item in &parts[1..] {
                        let raw_pk = item
                            .as_str()
                            .map(str::trim)
                            .ok_or_else(|| "NUT-11 'refund' entry must be a string.".to_string())?;
                        if !nostrblue_protocol::cashu_types::is_valid_compressed_secp256k1_pubkey_hex(
                            raw_pk,
                        ) {
                            return Err(
                                "NUT-11 'refund' entry must be a valid 33-byte compressed pubkey."
                                    .to_string(),
                            );
                        }
                        rkeys.push(raw_pk.to_ascii_lowercase());
                    }
                    refund_keys = Some(rkeys);
                }
                _ => {}
            }
        }

        if let Some(ref sf) = sigflag
            && sf != "SIG_INPUTS"
        {
            return Err(format!(
                "Cashu escrow sigflag '{sf}' is not SIG_INPUTS."
            ));
        }
        if n_sigs != Some(2) {
            return Err(format!(
                "Cashu escrow must require n_sigs == 2 (got {:?}).",
                n_sigs
            ));
        }
        let mut signing_set: HashSet<&str> = HashSet::with_capacity(1 + extra_pubkeys.len());
        signing_set.insert(data_pk.as_str());
        for pk in &extra_pubkeys {
            signing_set.insert(pk.as_str());
        }
        if signing_set.len() != 1 + extra_pubkeys.len() {
            return Err("Cashu escrow spending condition repeats a pubkey.".to_string());
        }
        if signing_set != expected_keys {
            return Err(
                "Cashu escrow pubkeys do not match expected {buyer, seller, mostro}.".to_string(),
            );
        }
        match refund_keys.as_deref() {
            Some([only]) if only == &p_s => {}
            _ => {
                return Err(
                    "Cashu escrow refund keys must be exactly [seller].".to_string(),
                );
            }
        }
        if let Some(nsr) = n_sigs_refund
            && nsr != 1
        {
            return Err(format!(
                "Cashu escrow n_sigs_refund must be 1 when specified (got {nsr})."
            ));
        }
        let proof_lt = locktime.ok_or_else(|| {
            "Cashu escrow proof secret must carry a 'locktime' tag.".to_string()
        })?;
        min_locktime_observed =
            Some(min_locktime_observed.map_or(proof_lt, |prev| prev.min(proof_lt)));
    }

    let min_lt = min_locktime_observed
        .ok_or_else(|| "Cashu escrow token missing locktime.".to_string())?;
    if min_lt < min_locktime_secs {
        return Err(format!(
            "Cashu escrow minimum locktime ({min_lt}) is below the required daemon floor ({min_locktime_secs})."
        ));
    }

    Ok((canonical_mint, decoded.total_amount))
}

/// Extract the effective NUT-11 `locktime` unix timestamp from a Cashu 2-of-3
/// escrow token's proof secrets (taking the maximum locktime across all proofs,
/// since solo refund requires every proof's locktime to have elapsed).
pub fn extract_token_locktime(token: &str) -> Option<i64> {
    let decoded = nostrblue_protocol::cashu_types::decode_cashu_token_offline(token.trim()).ok()?;
    let mut max_locktime: Option<i64> = None;
    for secret in &decoded.secrets {
        let Ok(json) = serde_json::from_str::<serde_json::Value>(secret) else {
            continue;
        };
        let Some(tags) = json
            .as_array()
            .and_then(|arr| arr.get(1))
            .and_then(|obj| obj.get("tags"))
            .and_then(|t| t.as_array())
        else {
            continue;
        };
        for tag in tags {
            let Some(parts) = tag.as_array() else {
                continue;
            };
            if parts.first().and_then(|v| v.as_str()) == Some("locktime")
                && let Some(raw_lt) = parts.get(1)
            {
                let parsed = raw_lt
                    .as_i64()
                    .or_else(|| raw_lt.as_str().and_then(|s| s.trim().parse::<i64>().ok()));
                if let Some(lt) = parsed.filter(|&v| v > 0) {
                    max_locktime = Some(max_locktime.map_or(lt, |prev| prev.max(lt)));
                }
            }
        }
    }
    max_locktime
}

/// Submit an externally created (or locally locked) 2-of-3 Cashu token to the
/// Mostro daemon via `Action::AddCashuEscrow(Payload::CashuLockProof)`.
/// Works on ALL targets including `playstore`.
pub async fn submit_cashu_escrow_proof(
    order_id: &str,
    token: String,
    mint_url: String,
    fee_token: Option<String>,
) -> Result<(), String> {
    let token = token.trim().to_string();
    let raw_mint_url = mint_url.trim().to_string();
    if token.is_empty() {
        return Err("Cashu escrow token is required.".to_string());
    }
    let mut trade =
        trade_store::find_by_order_id(order_id).ok_or("Trade not found locally.")?;
    let expected_sats = trade
        .sats_amount
        .and_then(|s| u64::try_from(s).ok())
        .unwrap_or(0);
    let order_uuid = Uuid::parse_str(&trade.order_id)
        .map_err(|_| "Wait for daemon confirmation before locking Cashu escrow.".to_string())?;
    let buyer_pubkey = trade
        .counterparty_pubkey
        .clone()
        .filter(|s| !s.is_empty())
        .ok_or("Counterparty trade pubkey not yet revealed by daemon.")?;
    let mostro_keys = keys::try_get().ok_or("Mostro keys not initialized.")?;
    let resolved = node_config::resolve_daemon_for_trade(&trade)?;
    let node = resolved.config;
    let node_pk = resolved.pubkey;
    let trade_keys =
        mostro_keys.get_trade_key_for_trade(trade.trade_index, trade.privacy_mode)?;
    let seller_pubkey = trade_keys.public_key().to_hex();

    let locktime_days = node
        .cashu_escrow_locktime_days
        .filter(|&d| d > 0)
        .unwrap_or(DEFAULT_LOCKTIME_DAYS);
    let min_locktime_secs = crate::platform::timestamp::now_secs()
        .saturating_add(locktime_days.saturating_mul(86_400));

    // Validate explicit Sat unit, canonical normalized mint binding, exact
    // amount, and full offline NUT-11 2-of-3 spending conditions + min locktime
    // strictly BEFORE persisting `trade.cashu_escrow_token` or `trade.cashu_mint_url`.
    let (canonical_mint_url, _validated_sats) = validate_escrow_token_for_submission(
        &token,
        &raw_mint_url,
        trade.cashu_mint_url.as_deref(),
        expected_sats,
        &buyer_pubkey,
        &seller_pubkey,
        &node_pk.to_hex(),
        min_locktime_secs,
    )?;

    let clean_fee_token = fee_token
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut lock_proof = CashuLockProof::new(
        token.clone(),
        canonical_mint_url.clone(),
        buyer_pubkey,
        seller_pubkey,
        node_pk.to_hex(),
    );
    if let Some(ref ft) = clean_fee_token {
        lock_proof = lock_proof.with_fee_token(ft.clone());
    }

    // CRITICAL FUND SAFETY (B14): Persist the validated 2-of-3 Cashu token and
    // canonical mint into dedicated `Trade` fields BEFORE sending the Nostr DM
    // so a relay/PoW/signing failure never loses the already-swapped ecash token.
    trade.cashu_escrow_token = Some(token.clone());
    if clean_fee_token.is_some() {
        trade.cashu_fee_token = clean_fee_token;
    }
    if trade
        .cashu_mint_url
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
    {
        trade.cashu_mint_url = Some(canonical_mint_url);
    }
    trade_store::upsert(trade.clone());
    let _ = trade_store::publish().await;

    let message = flow::add_cashu_escrow(
        trade.privacy_mode,
        order_uuid,
        trade.trade_index.unwrap_or(0),
        lock_proof,
    );
    let sent_action = message.get_inner_message_kind().action.clone();
    let trade_pk_hex = trade_keys.public_key().to_hex();
    let pow = resolve_effective_pow_for_action_from_sender(
        &node,
        node_pk,
        &sent_action,
        Some(&trade_pk_hex),
    )
    .await;
    let signing_identity = mostro_keys.signing_identity_keys(&trade_keys, trade.privacy_mode);

    if let Some(client) = crate::stores::nostr_client::get_client() {
        let _ = crate::stores::relay::specialty::ensure_gossip_relays_connected_bounded(
            &client,
            &[],
            &node.relays,
            std::time::Duration::from_secs(4),
        )
        .await;
    }
    send_mostro_message(
        &message,
        signing_identity,
        &trade_keys,
        node_pk,
        &node.relays,
        pow,
    )
    .await?;

    Ok(())
}

// ============================================================================
// Cashu 2-of-3 Lock, Sign & Sweep via `MostroHostPort` (`#[cfg(feature = "cashu")]`)
// ============================================================================

/// Track A: Lock `trade.sats_amount` from `nostr.blue`'s Cashu wallet on `mint_url`
/// under Mostro's 2-of-3 NUT-11 conditions (plus an optional 1-of-1 `fee_token`
/// locked to `P_M` if the daemon charges a non-zero split fee), then submit
/// `Action::AddCashuEscrow(Payload::CashuLockProof)`.
#[cfg(feature = "cashu")]
pub async fn lock_escrow_from_wallet(order_id: &str, mint_url: &str) -> Result<String, String> {
    let canonical_mint =
        nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(mint_url)?;
    let trade = trade_store::find_by_order_id(order_id).ok_or("Trade not found locally.")?;
    if let Some(existing) = trade
        .cashu_mint_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let existing_canon =
            nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(existing)?;
        if existing_canon != canonical_mint {
            return Err(format!(
                "Cannot lock Cashu escrow on '{canonical_mint}': trade is bound to '{existing_canon}'."
            ));
        }
    }
    let order_sats = trade
        .sats_amount
        .and_then(|s| u64::try_from(s).ok())
        .filter(|&s| s > 0)
        .ok_or("Order satoshi amount is not set yet.")?;
    let buyer_pk = trade
        .counterparty_pubkey
        .clone()
        .filter(|s| !s.is_empty())
        .ok_or("Buyer trade pubkey not yet received from daemon.")?;
    let mostro_keys = keys::try_get().ok_or("Mostro keys not initialized.")?;
    // CRITICAL FUND SAFETY: pin `P_M` strictly to the trade's own hosting daemon
    // (`trade.daemon_pubkey`), NEVER the globally browsed `MOSTRO_NODE_CONFIG`,
    // so switching daemons can never lock seller ecash to the wrong pubkey.
    let resolved = node_config::resolve_daemon_for_trade(&trade)?;
    let mut node = resolved.config;
    let node_pk = resolved.pubkey;
    // Refresh kind-38385 daemon capabilities when `cashu_escrow_locktime_days`
    // is unhydrated so we match the daemon's live locktime floor (default 15d).
    if node.cashu_escrow_locktime_days.is_none() {
        let _ = super::client::fetch_and_apply_daemon_info(node_pk, &node.relays).await;
        if let Ok(refreshed) = node_config::resolve_daemon_for_trade(&trade) {
            node = refreshed.config;
        }
    }
    let trade_keys =
        mostro_keys.get_trade_key_for_trade(trade.trade_index, trade.privacy_mode)?;
    let seller_pk = trade_keys.public_key().to_hex();

    let locktime_days = node
        .cashu_escrow_locktime_days
        .filter(|&d| d > 0)
        .unwrap_or(DEFAULT_LOCKTIME_DAYS);
    let now = crate::platform::timestamp::now_secs();
    let locktime_secs = now
        .saturating_add(locktime_days.saturating_mul(86_400))
        .saturating_add(LOCKTIME_BUFFER_SECS);

    let port = nostrblue_core::lifecycle::mostro_host_port()
        .ok_or("Mostro host wallet bridge is not initialized.")?;
    let escrow_token = port
        .cashu_lock_2of3_escrow(
            canonical_mint.clone(),
            order_sats,
            buyer_pk,
            seller_pk,
            node_pk.to_hex(),
            locktime_secs,
        )
        .await?;

    // Persist the swapped 2-of-3 token IMMEDIATELY before attempting DM submission
    // so a failure in `submit_cashu_escrow_proof` can never orphan seller funds.
    if let Some(mut saved_trade) = trade_store::find_by_order_id(order_id) {
        saved_trade.cashu_escrow_token = Some(escrow_token.clone());
        if saved_trade
            .cashu_mint_url
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
        {
            saved_trade.cashu_mint_url = Some(canonical_mint.clone());
        }
        trade_store::upsert(saved_trade);
        let _ = trade_store::publish().await;
    }

    // Do NOT mint a separate 1-of-1 `fee_token`: `mostrod v0.20.5` ignores
    // `CashuLockProof.fee_token` completely (TA-1f not implemented), so locking
    // sats to `node_pk` would silently burn seller funds.
    submit_cashu_escrow_proof(order_id, escrow_token.clone(), canonical_mint, None).await?;
    Ok(escrow_token)
}

#[cfg(not(feature = "cashu"))]
pub async fn lock_escrow_from_wallet(_order_id: &str, _mint_url: &str) -> Result<String, String> {
    Err("Built-in Cashu wallet is disabled in this build. Paste an externally created 2-of-3 Cashu token below.".to_string())
}

/// Sign every proof secret in `token_str` using `trade_keys` (NUT-11 `SIG_INPUTS`)
/// to produce a `CashuPeerEscrowBundle` for Track B (Seller → Buyer release) or
/// Track C (Buyer → Seller cooperative cancel refund).
#[cfg(feature = "cashu")]
pub fn sign_escrow_token_for_peer(
    token_str: &str,
    trade_keys: &nostr::key::Keys,
    mint_url_hint: Option<String>,
) -> Result<CashuPeerEscrowBundle, String> {
    let port = nostrblue_core::lifecycle::mostro_host_port()
        .ok_or("Mostro host wallet bridge is not initialized.")?;
    let signed = port.cashu_sign_escrow_token(
        token_str,
        &trade_keys.secret_key().to_secret_hex(),
        mint_url_hint,
    )?;
    Ok(CashuPeerEscrowBundle {
        token: signed.token,
        mint_url: signed.mint_url,
        signatures: signed
            .signatures
            .into_iter()
            .map(|(s, sig)| CashuProofSignature::new(s, sig))
            .collect(),
    })
}

#[cfg(not(feature = "cashu"))]
pub fn sign_escrow_token_for_peer(
    _token_str: &str,
    _trade_keys: &nostr::key::Keys,
    _mint_url_hint: Option<String>,
) -> Result<CashuPeerEscrowBundle, String> {
    Err("Built-in Cashu signing is disabled in this build.".to_string())
}

/// Track B/C/D: Combine peer or daemon (`P_M`) signatures with our trade secret
/// key (or use sole seller refund key post-locktime) and sweep the locked 2-of-3
/// Cashu token directly into `nostr.blue`'s NIP-60 Cashu wallet.
///
/// Validates explicit `Sat` unit, canonical mint binding against `mint_url_hint`,
/// and exact `expected_sats` (when known) strictly offline BEFORE delegating to
/// the Cashu wallet host port (`P1-21`).
#[cfg(feature = "cashu")]
pub async fn sweep_escrow_token_to_wallet(
    token_str: &str,
    external_sigs: &[CashuProofSignature],
    trade_keys: &nostr::key::Keys,
    mint_url_hint: Option<&str>,
    expected_sats: Option<u64>,
) -> Result<u64, String> {
    let (canonical_mint, _validated_sats) =
        validate_escrow_sweep_token_offline(token_str, mint_url_hint, expected_sats)?;
    let port = nostrblue_core::lifecycle::mostro_host_port()
        .ok_or("Mostro host wallet bridge is not initialized.")?;
    let sigs: Vec<(String, String)> = external_sigs
        .iter()
        .map(|s| (s.secret.clone(), s.signature.clone()))
        .collect();
    port.cashu_sweep_escrow_token(
        token_str.to_string(),
        sigs,
        trade_keys.secret_key().to_secret_hex(),
        Some(canonical_mint),
        expected_sats,
    )
    .await
}

#[cfg(not(feature = "cashu"))]
pub async fn sweep_escrow_token_to_wallet(
    _token_str: &str,
    _external_sigs: &[CashuProofSignature],
    _trade_keys: &nostr::key::Keys,
    _mint_url_hint: Option<&str>,
    _expected_sats: Option<u64>,
) -> Result<u64, String> {
    Err("Built-in Cashu wallet is disabled in this build. Copy the token and signatures to sweep with an external Cashu wallet.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_escrow_bundle_roundtrip() {
        let bundle = CashuPeerEscrowBundle {
            token: "cashuBtest123".to_string(),
            mint_url: Some("https://mint.example.com".to_string()),
            signatures: vec![CashuProofSignature::new(
                "secret-0".to_string(),
                "deadbeef".to_string(),
            )],
        };
        let encoded = format_peer_escrow_bundle(&bundle).unwrap();
        let decoded = extract_peer_escrow_bundle(&encoded).expect("must extract");
        assert_eq!(decoded, bundle);
    }

    fn make_cashu_a_token(amount: u64, locktime: Option<i64>) -> String {
        use base64::Engine;
        let secret = match locktime {
            Some(lt) => serde_json::json!([
                "P2PK",
                {
                    "nonce": "abcd",
                    "data": "02".to_string() + &"11".repeat(32),
                    "tags": [["n_sigs", "2"], ["locktime", lt.to_string()]]
                }
            ])
            .to_string(),
            None => "plain-secret".to_string(),
        };
        let body = serde_json::json!({
            "token": [{
                "mint": "https://mint.example.com",
                "proofs": [{
                    "id": "009a1f293253e41e",
                    "amount": amount,
                    "secret": secret,
                    "C": "02".to_string() + &"22".repeat(32)
                }]
            }],
            "unit": "sat"
        });
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&body).unwrap());
        format!("cashuA{b64}")
    }

    #[test]
    fn escrow_token_exact_amount_and_locktime_validation() {
        let exact = make_cashu_a_token(10_000, Some(1_750_000_000));
        assert_eq!(validate_escrow_token_exact_amount(&exact, 10_000).unwrap(), 10_000);
        // Fee-inflated token (10,002 instead of 10,000) must be rejected before submission.
        let inflated = make_cashu_a_token(10_002, Some(1_750_000_000));
        assert!(validate_escrow_token_exact_amount(&inflated, 10_000).is_err());
        // Short token must also be rejected.
        let short = make_cashu_a_token(9_999, Some(1_750_000_000));
        assert!(validate_escrow_token_exact_amount(&short, 10_000).is_err());
        // NUT-11 locktime is parsed directly from proof secrets.
        assert_eq!(extract_token_locktime(&exact), Some(1_750_000_000));
        let no_lt = make_cashu_a_token(10_000, None);
        assert_eq!(extract_token_locktime(&no_lt), None);
    }

    #[test]
    fn parse_stored_pm_signatures_accepts_object_and_json_array_formats() {
        let sigs = vec![
            CashuProofSignature::new("sec-a".to_string(), "sig-a".to_string()),
            CashuProofSignature::new("sec-b".to_string(), "sig-b".to_string()),
        ];
        let mut trade = crate::stores::mostro::trade_store::tests::default_test_trade(
            crate::stores::mostro::trade_store::TradeStatus::Dispute,
        );
        // Single-object per entry format (used by apply_mostro_action_from)
        trade.cashu_pm_signatures = sigs
            .iter()
            .map(|s| serde_json::to_string(s).unwrap())
            .collect();
        assert_eq!(parse_stored_pm_signatures(&trade), sigs);
        // JSON array format
        trade.cashu_pm_signatures = vec![serde_json::to_string(&sigs).unwrap()];
        assert_eq!(parse_stored_pm_signatures(&trade), sigs);
        trade.cashu_pm_signatures = vec!["not-json".to_string()];
        assert!(parse_stored_pm_signatures(&trade).is_empty());
    }

    fn make_custom_cashu_a_token(
        mint: &str,
        unit: Option<&str>,
        proofs: Vec<(u64, String)>,
    ) -> String {
        use base64::Engine;
        let proof_objs: Vec<serde_json::Value> = proofs
            .into_iter()
            .map(|(amount, secret)| {
                serde_json::json!({
                    "id": "009a1f293253e41e",
                    "amount": amount,
                    "secret": secret,
                    "C": format!("02{}", "22".repeat(32))
                })
            })
            .collect();
        let mut body = serde_json::json!({
            "token": [{
                "mint": mint,
                "proofs": proof_objs
            }]
        });
        if let Some(u) = unit {
            body["unit"] = serde_json::Value::String(u.to_string());
        }
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&body).unwrap());
        format!("cashuA{b64}")
    }

    fn p2pk_secret(
        nonce: &str,
        data: &str,
        tags: Vec<Vec<&str>>,
    ) -> String {
        serde_json::json!([
            "P2PK",
            {
                "nonce": nonce,
                "data": data,
                "tags": tags
            }
        ])
        .to_string()
    }

    #[test]
    fn escrow_submission_validates_explicit_sat_canonical_mint_and_nut11_2of3() {
        let k_buyer = nostr::key::Keys::generate();
        let k_seller = nostr::key::Keys::generate();
        let k_mostro = nostr::key::Keys::generate();
        let b_hex = k_buyer.public_key().to_hex();
        let s_hex = k_seller.public_key().to_hex();
        let m_hex = k_mostro.public_key().to_hex();
        let p_b = format!("02{b_hex}");
        let p_s = format!("02{s_hex}");
        let p_m = format!("02{m_hex}");
        let min_lt = 1_800_000_000u64;
        let lt_str = (min_lt + 3_600).to_string();

        let valid_sec_1 = p2pk_secret(
            "nonce-1",
            &p_b,
            vec![
                vec!["pubkeys", &p_s, &p_m],
                vec!["n_sigs", "2"],
                vec!["locktime", &lt_str],
                vec!["refund", &p_s],
                vec!["sigflag", "SIG_INPUTS"],
            ],
        );
        let valid_sec_2 = p2pk_secret(
            "nonce-2",
            &p_m,
            vec![
                vec!["pubkeys", &p_b, &p_s],
                vec!["n_sigs", "2"],
                vec!["locktime", &(min_lt + 7_200).to_string()],
                vec!["refund", &p_s],
                vec!["n_sigs_refund", "1"],
            ],
        );

        let valid_tok = make_custom_cashu_a_token(
            "HTTPS://Mint.Example.com:443/",
            Some("sat"),
            vec![(6_000, valid_sec_1.clone()), (4_000, valid_sec_2.clone())],
        );
        let (canon_mint, amt) = validate_escrow_token_for_submission(
            &valid_tok,
            "https://mint.example.com/",
            Some("https://MINT.example.com"),
            10_000,
            &b_hex,
            &s_hex,
            &m_hex,
            min_lt,
        )
        .expect("valid 2-of-3 Sat escrow token must pass");
        assert_eq!(canon_mint, "https://mint.example.com");
        assert_eq!(amt, 10_000);

        // Explicit `Sat` unit required (reject absent, msat, usd).
        let no_unit = make_custom_cashu_a_token(
            "https://mint.example.com",
            None,
            vec![(10_000, valid_sec_1.clone())],
        );
        assert!(
            validate_escrow_token_for_submission(
                &no_unit,
                "https://mint.example.com",
                None,
                10_000,
                &b_hex,
                &s_hex,
                &m_hex,
                min_lt,
            )
            .is_err()
        );
        let msat_tok = make_custom_cashu_a_token(
            "https://mint.example.com",
            Some("msat"),
            vec![(10_000, valid_sec_1.clone())],
        );
        assert!(
            validate_escrow_token_for_submission(
                &msat_tok,
                "https://mint.example.com",
                None,
                10_000,
                &b_hex,
                &s_hex,
                &m_hex,
                min_lt,
            )
            .is_err()
        );

        // Canonical mint mismatch vs existing `trade.cashu_mint_url` rejected (never overwritten).
        assert!(
            validate_escrow_token_for_submission(
                &valid_tok,
                "https://mint.example.com",
                Some("https://other-mint.example.com"),
                10_000,
                &b_hex,
                &s_hex,
                &m_hex,
                min_lt,
            )
            .is_err()
        );
        // Credentials / query / fragment / >512B mint URLs rejected.
        for bad_mint in [
            "https://user:pass@mint.example.com",
            "https://mint.example.com/?x=1",
            "https://mint.example.com/#frag",
        ] {
            assert!(
                validate_escrow_token_for_submission(
                    &valid_tok,
                    bad_mint,
                    None,
                    10_000,
                    &b_hex,
                    &s_hex,
                    &m_hex,
                    min_lt,
                )
                .is_err()
            );
        }

        // Duplicate standard NUT-11 tag (`refund` / `locktime` / `n_sigs` / `sigflag`) rejected.
        let dup_refund = p2pk_secret(
            "nonce-dup",
            &p_b,
            vec![
                vec!["pubkeys", &p_s, &p_m],
                vec!["n_sigs", "2"],
                vec!["locktime", &lt_str],
                vec!["refund", &p_s],
                vec!["refund", &p_b],
            ],
        );
        let dup_tok = make_custom_cashu_a_token(
            "https://mint.example.com",
            Some("sat"),
            vec![(10_000, dup_refund)],
        );
        let dup_err = validate_escrow_token_for_submission(
            &dup_tok,
            "https://mint.example.com",
            None,
            10_000,
            &b_hex,
            &s_hex,
            &m_hex,
            min_lt,
        )
        .unwrap_err();
        assert!(dup_err.contains("Duplicate standard NUT-11"), "got: {dup_err}");

        // `SIG_ALL` rejected.
        let sig_all_sec = p2pk_secret(
            "nonce-sa",
            &p_b,
            vec![
                vec!["pubkeys", &p_s, &p_m],
                vec!["n_sigs", "2"],
                vec!["locktime", &lt_str],
                vec!["refund", &p_s],
                vec!["sigflag", "SIG_ALL"],
            ],
        );
        let sig_all_tok = make_custom_cashu_a_token(
            "https://mint.example.com",
            Some("sat"),
            vec![(10_000, sig_all_sec)],
        );
        assert!(
            validate_escrow_token_for_submission(
                &sig_all_tok,
                "https://mint.example.com",
                None,
                10_000,
                &b_hex,
                &s_hex,
                &m_hex,
                min_lt,
            )
            .is_err()
        );

        // HTLC secret rejected.
        let htlc_sec = serde_json::json!([
            "HTLC",
            {
                "nonce": "n-htlc",
                "data": "aa".repeat(32),
                "tags": [["pubkeys", &p_b, &p_s, &p_m], ["n_sigs", "2"], ["locktime", &lt_str], ["refund", &p_s]]
            }
        ])
        .to_string();
        let htlc_tok = make_custom_cashu_a_token(
            "https://mint.example.com",
            Some("sat"),
            vec![(10_000, htlc_sec)],
        );
        assert!(
            validate_escrow_token_for_submission(
                &htlc_tok,
                "https://mint.example.com",
                None,
                10_000,
                &b_hex,
                &s_hex,
                &m_hex,
                min_lt,
            )
            .is_err()
        );

        // Multi-proof min-locktime check rejects if ANY proof is below floor,
        // while `extract_token_locktime` still returns MAX locktime for solo refund.
        let short_lt = (min_lt - 10).to_string();
        let long_lt = (min_lt + 50_000).to_string();
        let short_sec = p2pk_secret(
            "nonce-short",
            &p_b,
            vec![
                vec!["pubkeys", &p_s, &p_m],
                vec!["n_sigs", "2"],
                vec!["locktime", &short_lt],
                vec!["refund", &p_s],
            ],
        );
        let long_sec = p2pk_secret(
            "nonce-long",
            &p_b,
            vec![
                vec!["pubkeys", &p_s, &p_m],
                vec!["n_sigs", "2"],
                vec!["locktime", &long_lt],
                vec!["refund", &p_s],
            ],
        );
        let mixed_lt_tok = make_custom_cashu_a_token(
            "https://mint.example.com",
            Some("sat"),
            vec![(5_000, short_sec), (5_000, long_sec)],
        );
        assert!(
            validate_escrow_token_for_submission(
                &mixed_lt_tok,
                "https://mint.example.com",
                None,
                10_000,
                &b_hex,
                &s_hex,
                &m_hex,
                min_lt,
            )
            .is_err(),
            "submission must enforce MIN locktime across all proofs"
        );
        assert_eq!(
            extract_token_locktime(&mixed_lt_tok),
            Some((min_lt + 50_000) as i64),
            "solo refund helper must preserve MAX locktime across all proofs"
        );
    }
}
