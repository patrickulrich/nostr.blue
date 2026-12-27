//! Native Mostro Cashu 2-of-3 Escrow lifecycle (`mostro v0.20.5` Tracks A–D).
//!
//! Play Store compliance: all `cdk` wallet operations are strictly gated behind
//! `#[cfg(feature = "cashu")]`. Non-`cashu` builds (`playstore`) retain pure
//! wire helpers, manual 2-of-3 token submission, and P2P signature parsing.

use super::client::{resolve_effective_pow_for_action, send_mostro_message};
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
pub fn parse_stored_pm_signatures(trade: &Trade) -> Vec<CashuProofSignature> {
    trade
        .cashu_pm_signatures
        .iter()
        .filter_map(|json| serde_json::from_str::<CashuProofSignature>(json).ok())
        .collect()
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
    let pow = resolve_effective_pow_for_action(&node, node_pk, &sent_action).await;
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
// Native CDK 0.18.8 2-of-3 Lock, Sign & Sweep (`#[cfg(feature = "cashu")]`)
// ============================================================================

/// Convert a 64-character x-only Nostr hex pubkey to a compressed SEC1 `02<hex>`
/// `cdk::nuts::PublicKey` (matching `mostro/src/cashu/mod.rs:634`).
#[cfg(feature = "cashu")]
pub fn xonly_hex_to_cdk_pubkey(xonly_hex: &str) -> Result<cdk::nuts::PublicKey, String> {
    let trimmed = xonly_hex.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "Expected 64-char x-only hex pubkey, got {} chars",
            trimmed.len()
        ));
    }
    cdk::nuts::PublicKey::from_hex(format!("02{}", trimmed.to_ascii_lowercase()))
        .map_err(|e| format!("Invalid Cashu pubkey: {e}"))
}

/// Build the exact NUT-11 2-of-3 P2PK spending conditions required by `mostro`:
/// - `data = P_B`, `pubkeys = [P_S, P_M]`, `num_sigs = 2`, `sig_flag = SIG_INPUTS`
/// - `locktime = locktime_secs`, `refund_keys = [P_S]`, `num_sigs_refund = 1`
#[cfg(feature = "cashu")]
pub fn build_2of3_escrow_conditions(
    buyer_xonly_hex: &str,
    seller_xonly_hex: &str,
    mostro_xonly_hex: &str,
    locktime_secs: u64,
) -> Result<cdk::nuts::SpendingConditions, String> {
    use cdk::nuts::{Conditions, SigFlag, SpendingConditions};
    let p_b = xonly_hex_to_cdk_pubkey(buyer_xonly_hex)?;
    let p_s = xonly_hex_to_cdk_pubkey(seller_xonly_hex)?;
    let p_m = xonly_hex_to_cdk_pubkey(mostro_xonly_hex)?;
    if p_b == p_s || p_b == p_m || p_s == p_m {
        return Err("Buyer, seller, and daemon pubkeys must be distinct.".to_string());
    }
    let conditions = Conditions::new(
        Some(locktime_secs),
        Some(vec![p_s, p_m]),
        Some(vec![p_s]),
        Some(2),
        Some(SigFlag::SigInputs),
        Some(1),
    )
    .map_err(|e| format!("Invalid 2-of-3 Cashu escrow conditions: {e}"))?;
    Ok(SpendingConditions::new_p2pk(p_b, Some(conditions)))
}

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

    let conditions =
        build_2of3_escrow_conditions(&buyer_pk, &seller_pk, &node_pk.to_hex(), locktime_secs)?;

    let escrow_token = crate::stores::cashu::send::send_tokens_with_conditions(
        mint_url.to_string(),
        order_sats,
        conditions,
        false,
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
    use cdk::nuts::{SecretKey as CdkSecretKey, Token};
    use std::str::FromStr;

    let token = Token::from_str(token_str.trim())
        .map_err(|e| format!("Invalid Cashu escrow token: {e}"))?;
    let cdk_sk = CdkSecretKey::from_hex(trade_keys.secret_key().to_secret_hex())
        .map_err(|e| format!("Invalid trade secret key: {e}"))?;
    let secrets = token.token_secrets();
    if secrets.is_empty() {
        return Err("Cashu escrow token contains no proofs.".to_string());
    }
    let mut signatures = Vec::with_capacity(secrets.len());
    for secret in secrets {
        let sig = cdk_sk
            .sign(&secret.to_bytes())
            .map_err(|e| format!("Failed to sign Cashu proof secret: {e}"))?;
        signatures.push(CashuProofSignature::new(
            secret.to_string(),
            sig.to_string(),
        ));
    }
    let mint_url = token
        .mint_url()
        .ok()
        .map(|u| u.to_string())
        .or(mint_url_hint);
    Ok(CashuPeerEscrowBundle {
        token: token_str.trim().to_string(),
        mint_url,
        signatures,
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
    use cdk::nuts::{P2PKWitness, SecretKey as CdkSecretKey, Token, Witness};
    use std::str::FromStr;

    let token = Token::from_str(token_str.trim())
        .map_err(|e| format!("Invalid Cashu token: {e}"))?;
    let mint_url = token
        .mint_url()
        .map(|u| u.to_string())
        .ok()
        .or_else(|| mint_url_hint.map(|s| s.to_string()))
        .ok_or("Could not determine Cashu mint URL from token.")?;

    // Extract raw proofs using the mint's keysets via ephemeral wallet.
    let norm_mint = crate::stores::cashu::normalize_mint_url(&mint_url);
    if !crate::stores::cashu_cdk_bridge::has_mint(&norm_mint).await {
        crate::stores::cashu::mint_mgmt::validate_mint_for_wallet(&norm_mint).await?;
    }
    let temp_wallet =
        crate::stores::cashu::internal::create_ephemeral_wallet(&norm_mint, vec![]).await?;
    let keysets = crate::stores::cashu::keyset::wallet_keyset_infos(&temp_wallet)
        .await
        .map_err(|e| format!("Failed to fetch mint keysets: {e}"))?;
    let mut proofs = token
        .proofs(&keysets)
        .map_err(|e| format!("Failed to decode Cashu proofs from token: {e}"))?;
    if proofs.is_empty() {
        return Err("Cashu token contains no proofs.".to_string());
    }

    // Attach external witness signature(s) (from Seller on Track B, Buyer on
    // Track C, or Mostro `P_M` on Track D / dispute) matching each proof secret.
    for proof in proofs.iter_mut() {
        let secret_str = proof.secret.to_string();
        let matching: Vec<String> = external_sigs
            .iter()
            .filter(|s| s.secret == secret_str && !s.signature.trim().is_empty())
            .map(|s| s.signature.trim().to_string())
            .collect();
        if !matching.is_empty() {
            match proof.witness.as_mut() {
                Some(w) => w.add_signatures(matching),
                None => {
                    proof.witness = Some(Witness::P2PKWitness(P2PKWitness {
                        signatures: matching,
                    }));
                }
            }
        }
    }

    let my_cdk_sk = CdkSecretKey::from_hex(trade_keys.secret_key().to_secret_hex())
        .map_err(|e| format!("Invalid trade secret key: {e}"))?;

    crate::stores::cashu::receive::receive_proofs_with_extra_keys(
        &norm_mint,
        proofs,
        vec![my_cdk_sk],
        Some("Mostro Cashu 2-of-3 Escrow".to_string()),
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

    #[cfg(feature = "cashu")]
    #[test]
    fn build_2of3_escrow_conditions_matches_mostro_spec() {
        use cdk::nuts::{SigFlag, SpendingConditions};
        let buyer = nostr::key::Keys::generate().public_key().to_hex();
        let seller = nostr::key::Keys::generate().public_key().to_hex();
        let daemon = nostr::key::Keys::generate().public_key().to_hex();
        let locktime = 1_800_000_000u64;

        let cond = build_2of3_escrow_conditions(&buyer, &seller, &daemon, locktime)
            .expect("valid 2-of-3 conditions");
        match cond {
            SpendingConditions::P2PKConditions { data, conditions } => {
                let c = conditions.expect("must have conditions");
                assert_eq!(data, xonly_hex_to_cdk_pubkey(&buyer).unwrap());
                assert_eq!(c.num_sigs, Some(2));
                assert_eq!(c.sig_flag, SigFlag::SigInputs);
                assert_eq!(c.locktime, Some(locktime));
                assert_eq!(c.num_sigs_refund, Some(1));
                assert_eq!(
                    c.refund_keys,
                    Some(vec![xonly_hex_to_cdk_pubkey(&seller).unwrap()])
                );
                let extra = c.pubkeys.unwrap();
                assert_eq!(extra.len(), 2);
                assert!(extra.contains(&xonly_hex_to_cdk_pubkey(&seller).unwrap()));
                assert!(extra.contains(&xonly_hex_to_cdk_pubkey(&daemon).unwrap()));
            }
            other => panic!("expected P2PKConditions, got {other:?}"),
        }

        // Duplicate keys must be rejected
        assert!(build_2of3_escrow_conditions(&buyer, &buyer, &daemon, locktime).is_err());
    }
}
