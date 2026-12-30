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
#[cfg(feature = "cashu")]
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

/// Decode `token` offline and verify its sum of proof amounts matches
/// `expected_sats` **exactly** when `expected_sats > 0` (`mostrod` rejects
/// fee-inflated or short 2-of-3 tokens with `CantDo(InvalidCashuToken)`).
pub fn validate_escrow_token_exact_amount(token: &str, expected_sats: u64) -> Result<u64, String> {
    let decoded = nostrblue_protocol::cashu_types::decode_cashu_token_offline(token.trim())
        .map_err(|e| format!("Invalid Cashu escrow token: {e}"))?;
    if decoded.secrets.is_empty() {
        return Err("Cashu escrow token contains no proofs.".to_string());
    }
    if expected_sats > 0 && decoded.total_amount != expected_sats {
        return Err(format!(
            "Cashu escrow token amount ({} sats) does not match order amount ({expected_sats} sats). Mostro requires the locked 2-of-3 token to equal the exact order amount.",
            decoded.total_amount
        ));
    }
    Ok(decoded.total_amount)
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
    let mint_url = mint_url.trim().to_string();
    if token.is_empty() {
        return Err("Cashu escrow token is required.".to_string());
    }
    if !mint_url.starts_with("https://") && !mint_url.starts_with("http://localhost") && !mint_url.starts_with("http://127.0.0.1") {
        return Err("Cashu mint URL must start with https://.".to_string());
    }
    let mut trade =
        trade_store::find_by_order_id(order_id).ok_or("Trade not found locally.")?;
    let expected_sats = trade
        .sats_amount
        .and_then(|s| u64::try_from(s).ok())
        .unwrap_or(0);
    validate_escrow_token_exact_amount(&token, expected_sats)?;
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

    let clean_fee_token = fee_token
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut lock_proof = CashuLockProof::new(
        token.clone(),
        mint_url.clone(),
        buyer_pubkey,
        seller_pubkey,
        node_pk.to_hex(),
    );
    if let Some(ref ft) = clean_fee_token {
        lock_proof = lock_proof.with_fee_token(ft.clone());
    }

    // CRITICAL FUND SAFETY (B14): Persist the locked 2-of-3 Cashu token and mint
    // into dedicated immutable `Trade` fields BEFORE sending the Nostr DM so a
    // relay/PoW/signing failure never loses the already-swapped ecash token.
    trade.cashu_escrow_token = Some(token.clone());
    if clean_fee_token.is_some() {
        trade.cashu_fee_token = clean_fee_token;
    }
    trade.cashu_mint_url = Some(mint_url.clone());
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
    let trade = trade_store::find_by_order_id(order_id).ok_or("Trade not found locally.")?;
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
            mint_url.to_string(),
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
        saved_trade.cashu_mint_url = Some(mint_url.to_string());
        trade_store::upsert(saved_trade);
        let _ = trade_store::publish().await;
    }

    // Do NOT mint a separate 1-of-1 `fee_token`: `mostrod v0.20.5` ignores
    // `CashuLockProof.fee_token` completely (TA-1f not implemented), so locking
    // sats to `node_pk` would silently burn seller funds.
    submit_cashu_escrow_proof(order_id, escrow_token.clone(), mint_url.to_string(), None).await?;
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
#[cfg(feature = "cashu")]
pub async fn sweep_escrow_token_to_wallet(
    token_str: &str,
    external_sigs: &[CashuProofSignature],
    trade_keys: &nostr::key::Keys,
    mint_url_hint: Option<&str>,
) -> Result<u64, String> {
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
        mint_url_hint.map(str::to_string),
    )
    .await
}

#[cfg(not(feature = "cashu"))]
pub async fn sweep_escrow_token_to_wallet(
    _token_str: &str,
    _external_sigs: &[CashuProofSignature],
    _trade_keys: &nostr::key::Keys,
    _mint_url_hint: Option<&str>,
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
}
