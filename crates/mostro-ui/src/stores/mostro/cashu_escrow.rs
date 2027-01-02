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

/// Resolve the trade's expected 2-of-3 NUT-11 P2PK escrow specification
/// (`{buyer_pk, seller_pk, node_pk}`, canonical mint URL, expected satoshi
/// amount, `min_locktime_secs: None` for Track B/C/D).
///
/// Fails closed if our ephemeral trade pubkey, counterparty pubkey, daemon
/// pubkey, or authorized mint URL is missing or invalid.
pub fn build_escrow_spec_for_trade(
    trade: &Trade,
    our_trade_pubkey_hex: &str,
    node_pubkey_hex: &str,
    mint_url_fallback: Option<&str>,
) -> Result<nostrblue_core::lifecycle::MostroCashuEscrowSpec, String> {
    let our_pk = nostrblue_protocol::cashu_types::cashu_p2pk_xonly_hex(our_trade_pubkey_hex)?;
    let peer_raw = trade
        .counterparty_pubkey
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Counterparty trade pubkey not yet revealed by daemon.".to_string())?;
    let peer_pk = nostrblue_protocol::cashu_types::cashu_p2pk_xonly_hex(peer_raw)?;
    let node_pk = nostrblue_protocol::cashu_types::cashu_p2pk_xonly_hex(node_pubkey_hex)?;
    let (buyer_pk, seller_pk) = if trade.is_buyer() {
        (our_pk, peer_pk)
    } else {
        (peer_pk, our_pk)
    };
    let raw_mint = trade
        .cashu_mint_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| mint_url_fallback.map(str::trim).filter(|s| !s.is_empty()))
        .ok_or_else(|| "Authorized trade Cashu mint URL is required.".to_string())?;
    let canonical_mint =
        nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(raw_mint)?;
    let expected_sats = trade
        .sats_amount
        .and_then(|s| u64::try_from(s).ok())
        .filter(|&s| s > 0);
    Ok(nostrblue_core::lifecycle::MostroCashuEscrowSpec {
        buyer_pk,
        seller_pk,
        node_pk,
        canonical_mint_url: Some(canonical_mint),
        expected_sats,
        min_locktime_secs: None,
    })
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
/// Track B/C signing, peer-bundle trust, or buyer/seller sweep (`P0-17`, `P1-21`).
///
/// Enforces:
/// - Explicit `Sat` currency unit (rejects absent, `msat`, `usd`, etc.).
/// - Canonical normalized `mint_url` matching the trade's authorized mint.
/// - Exact `expected_sats` match when known (`Some(s)` with `s > 0`).
/// - Full NUT-11 2-of-3 P2PK structure across every proof via
///   `validate_escrow_token_2of3_structure` (`{P_B, P_S, P_M}`, `n_sigs == 2`,
///   `SIG_INPUTS`, `refund == [P_S]`, `locktime > 0`, zero duplicate proof secrets).
pub fn validate_escrow_sweep_token_offline(
    token: &str,
    expected_spec: &nostrblue_core::lifecycle::MostroCashuEscrowSpec,
) -> Result<(String, u64), String> {
    let raw_expected_mint = expected_spec
        .canonical_mint_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "Authorized trade Cashu mint URL is required before validating an escrow token."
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
    let expected_sats = expected_spec.expected_sats.filter(|&s| s > 0);
    nostrblue_protocol::cashu_types::validate_escrow_token_2of3_structure(
        &decoded,
        &expected_spec.buyer_pk,
        &expected_spec.seller_pk,
        &expected_spec.node_pk,
        Some(&expected_mint),
        expected_sats,
        expected_spec.min_locktime_secs,
    )?;
    Ok((expected_mint, decoded.total_amount))
}

/// Full offline seller-submit validation for Track A 2-of-3 Cashu escrow tokens (`P0-17`, `P1-21`).
///
/// Validates strictly offline BEFORE persisting `trade.cashu_escrow_token` or
/// `trade.cashu_mint_url`:
/// 1. Explicit `Sat` currency unit (rejects absent, `msat`, `usd`, etc.).
/// 2. Canonical normalized `mint_url` binding (rejects credentials, query,
///    fragment, non-public hosts, `>512` bytes, token-vs-submitted mismatch,
///    and mismatch against an existing `trade.cashu_mint_url`).
/// 3. Exact satoshi amount matching `expected_sats` (when `> 0`).
/// 4. Offline NUT-11 2-of-3 spending-condition validation across EVERY proof
///    via `validate_escrow_token_2of3_structure` (including duplicate-proof
///    rejection, `SIG_INPUTS`, `n_sigs == 2`, exact `{P_B, P_S, P_M}` set,
///    `refund == [P_S]`, and minimum `locktime >= min_locktime_secs`).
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
    let canonical_mint =
        nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(submitted_mint_url)?;
    if let Some(existing) = existing_trade_mint_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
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
    nostrblue_protocol::cashu_types::validate_escrow_token_2of3_structure(
        &decoded,
        buyer_xonly_hex,
        seller_xonly_hex,
        mostro_xonly_hex,
        Some(&canonical_mint),
        (expected_sats > 0).then_some(expected_sats),
        Some(min_locktime_secs),
    )?;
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
    let trade_keys = mostro_keys
        .require_ephemeral_trade_key(trade.trade_index, trade.my_trade_pubkey.as_deref())?;
    let trade_idx = trade
        .trade_index
        .filter(|&i| i > 0)
        .ok_or("Cashu escrow requires an ephemeral trade_index >= 1.")?;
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
        trade_idx,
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
    let trade_keys = mostro_keys
        .require_ephemeral_trade_key(trade.trade_index, trade.my_trade_pubkey.as_deref())?;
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
///
/// Validates full offline NUT-11 2-of-3 P2PK structure (`{P_B, P_S, P_M}`,
/// `n_sigs == 2`, `SIG_INPUTS`, `refund == [P_S]`, `locktime > 0`, explicit `Sat`,
/// canonical mint, exact amount, zero duplicate proof secrets) AND signer key
/// membership BEFORE invoking the host signing port (`P0-17`).
#[cfg(feature = "cashu")]
pub fn sign_escrow_token_for_peer(
    token_str: &str,
    trade_keys: &nostr::key::Keys,
    mint_url_hint: Option<String>,
    expected_spec: &nostrblue_core::lifecycle::MostroCashuEscrowSpec,
) -> Result<CashuPeerEscrowBundle, String> {
    let our_xonly = trade_keys.public_key().to_hex();
    let buyer_x = nostrblue_protocol::cashu_types::cashu_p2pk_xonly_hex(&expected_spec.buyer_pk)?;
    let seller_x = nostrblue_protocol::cashu_types::cashu_p2pk_xonly_hex(&expected_spec.seller_pk)?;
    if !our_xonly.eq_ignore_ascii_case(&buyer_x) && !our_xonly.eq_ignore_ascii_case(&seller_x) {
        return Err(
            "Refusing to sign Cashu escrow token: trade key is neither the buyer nor seller key."
                .to_string(),
        );
    }
    let (canonical_mint, _validated_sats) =
        validate_escrow_sweep_token_offline(token_str, expected_spec)?;
    let spec_for_port = nostrblue_core::lifecycle::MostroCashuEscrowSpec {
        buyer_pk: buyer_x,
        seller_pk: seller_x,
        node_pk: nostrblue_protocol::cashu_types::cashu_p2pk_xonly_hex(&expected_spec.node_pk)?,
        canonical_mint_url: Some(canonical_mint.clone()),
        expected_sats: expected_spec.expected_sats.filter(|&s| s > 0),
        min_locktime_secs: expected_spec.min_locktime_secs,
    };
    let port = nostrblue_core::lifecycle::mostro_host_port()
        .ok_or("Mostro host wallet bridge is not initialized.")?;
    let signed = port.cashu_sign_escrow_token(
        token_str,
        &trade_keys.secret_key().to_secret_hex(),
        mint_url_hint.or(Some(canonical_mint)),
        Some(&spec_for_port),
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
    _expected_spec: &nostrblue_core::lifecycle::MostroCashuEscrowSpec,
) -> Result<CashuPeerEscrowBundle, String> {
    Err("Built-in Cashu signing is disabled in this build.".to_string())
}

/// Track B/C/D: Combine peer or daemon (`P_M`) signatures with our trade secret
/// key (or use sole seller refund key post-locktime) and sweep the locked 2-of-3
/// Cashu token directly into `nostr.blue`'s NIP-60 Cashu wallet.
///
/// Validates explicit `Sat` unit, canonical mint binding, exact `expected_sats`
/// (when known), and full NUT-11 2-of-3 P2PK structure strictly offline BEFORE
/// delegating to the Cashu wallet host port (`P0-17`, `P1-21`).
#[cfg(feature = "cashu")]
pub async fn sweep_escrow_token_to_wallet(
    token_str: &str,
    external_sigs: &[CashuProofSignature],
    trade_keys: &nostr::key::Keys,
    expected_spec: &nostrblue_core::lifecycle::MostroCashuEscrowSpec,
) -> Result<u64, String> {
    let our_xonly = trade_keys.public_key().to_hex();
    let buyer_x = nostrblue_protocol::cashu_types::cashu_p2pk_xonly_hex(&expected_spec.buyer_pk)?;
    let seller_x = nostrblue_protocol::cashu_types::cashu_p2pk_xonly_hex(&expected_spec.seller_pk)?;
    if !our_xonly.eq_ignore_ascii_case(&buyer_x) && !our_xonly.eq_ignore_ascii_case(&seller_x) {
        return Err(
            "Refusing to sweep Cashu escrow token: trade key is neither the buyer nor seller key."
                .to_string(),
        );
    }
    let (canonical_mint, _validated_sats) =
        validate_escrow_sweep_token_offline(token_str, expected_spec)?;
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
        expected_spec.expected_sats.filter(|&s| s > 0),
    )
    .await
}

#[cfg(not(feature = "cashu"))]
pub async fn sweep_escrow_token_to_wallet(
    _token_str: &str,
    _external_sigs: &[CashuProofSignature],
    _trade_keys: &nostr::key::Keys,
    _expected_spec: &nostrblue_core::lifecycle::MostroCashuEscrowSpec,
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
        assert!(
            dup_err.to_ascii_lowercase().contains("duplicate"),
            "got: {dup_err}"
        );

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

        // Track B/C offline validation enforces NUT-11 2-of-3 structure with `min_locktime_secs = None`
        // (allows past/near locktime > 0 while rejecting Nostr event preimages, duplicate proofs, and wrong keys).
        let track_bc_spec = nostrblue_core::lifecycle::MostroCashuEscrowSpec {
            buyer_pk: b_hex.clone(),
            seller_pk: s_hex.clone(),
            node_pk: m_hex.clone(),
            canonical_mint_url: Some("https://mint.example.com".to_string()),
            expected_sats: Some(10_000),
            min_locktime_secs: None,
        };
        assert!(validate_escrow_sweep_token_offline(&valid_tok, &track_bc_spec).is_ok());
        // Track B/C accepts earlier positive locktime that failed Track A's 15-day floor.
        assert!(validate_escrow_sweep_token_offline(&mixed_lt_tok, &track_bc_spec).is_ok());
        // Duplicate proof secrets must be rejected in BOTH Track A and Track B/C.
        let dup_proof_tok = make_custom_cashu_a_token(
            "https://mint.example.com",
            Some("sat"),
            vec![(5_000, valid_sec_1.clone()), (5_000, valid_sec_1.clone())],
        );
        assert!(validate_escrow_sweep_token_offline(&dup_proof_tok, &track_bc_spec).is_err());
        assert!(validate_escrow_token_for_submission(
            &dup_proof_tok,
            "https://mint.example.com",
            None,
            10_000,
            &b_hex,
            &s_hex,
            &m_hex,
            min_lt,
        )
        .is_err());
        // Arbitrary Nostr event preimage secret (BIP-340 oracle attack) must be rejected.
        let oracle_tok = make_custom_cashu_a_token(
            "https://mint.example.com",
            Some("sat"),
            vec![(
                10_000,
                format!("[0,\"{b_hex}\",1700000000,1,[],\"oracle\"]"),
            )],
        );
        assert!(validate_escrow_sweep_token_offline(&oracle_tok, &track_bc_spec).is_err());
    }
}
