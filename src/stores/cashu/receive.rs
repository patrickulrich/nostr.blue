//! Receive operations
//!
//! Functions for receiving ecash tokens with optional DLEQ verification.
use super::internal::{
    cleanup_spent_proofs_internal, collect_p2pk_signing_keys, create_ephemeral_wallet,
    is_p2pk_unlock_error, is_token_already_spent_error, is_token_pending_error,
};
use super::proofs::{cdk_proof_to_proof_data, register_proofs_in_event_map};
use super::signals::{try_acquire_mint_lock, WALLET_TOKENS};
pub use super::types::ReceiveOptions as ReceiveTokensOptions;
use super::types::{
    ProofData, TokenData, WalletTokensStoreStoreExt,
};
use super::utils::{normalize_mint_url, sanitize_and_validate_token};
use crate::stores::cashu_cdk_bridge;
use dioxus::prelude::*;
/// P2PK lock info extracted from token preview
#[derive(Clone, Debug, Default)]
pub struct P2PKLockInfo {
    pub lock_pubkey_hex: String,
    pub is_ours: bool,
    pub is_p2bk: bool,
}
/// Token preview data extracted using CDK's get_token_data()
#[derive(Clone, Debug)]
pub struct TokenPreview {
    /// Mint URL
    pub mint_url: String,
    /// Total value in sats
    pub value: u64,
    /// Currency unit (usually "sat")
    pub unit: String,
    /// Optional memo from sender
    pub memo: Option<String>,
    /// Estimated fee to redeem (if known, from CDK TokenData)
    pub redeem_fee: Option<u64>,
    /// Number of proofs in token
    pub proof_count: usize,
    /// True if the mint is not yet in the user's wallet
    pub is_new_mint: bool,
    /// P2PK lock info if token is locked
    pub p2pk_locked: Option<P2PKLockInfo>,
}
/// Synchronous, strictly offline token summary parsed directly from a Cashu token string.
///
/// Used to enforce the unknown-mint trust prompt synchronously on submit (even
/// before the debounced network preview finishes) and to capture accurate mint URL
/// and amount when storing tokens for offline receive.
///
/// Returns `(normalized_mint_url, gross_value_sats, unit_str, is_new_mint)`.
pub fn parse_token_summary_offline(
    token_string: &str,
) -> Result<(String, u64, String, bool), String> {
    use cdk::nuts::Token;
    use std::str::FromStr;
    let sanitized = sanitize_and_validate_token(token_string)?;
    let token =
        Token::from_str(&sanitized).map_err(|e| format!("Invalid Cashu token format: {}", e))?;
    let mint_url = normalize_mint_url(
        &token
            .mint_url()
            .map_err(|e| format!("Token missing mint URL: {}", e))?
            .to_string(),
    );
    let value = u64::from(
        token
            .value()
            .map_err(|e| format!("Invalid token amount: {}", e))?,
    );
    let unit = token
        .unit()
        .map(|u| u.to_string())
        .unwrap_or_else(|| "sat".to_string());
    let is_new_mint = !super::mint_mgmt::get_mints()
        .iter()
        .any(|m| super::utils::mint_matches(m, &mint_url));
    Ok((mint_url, value, unit, is_new_mint))
}

/// Preview a token without receiving it
///
/// Uses CDK's get_token_data() to extract token information including:
/// - Mint URL and value
/// - Memo from sender
/// - Estimated redemption fee
///
/// This allows showing token details to the user before they decide to receive.
pub async fn preview_token(token_string: String) -> Result<TokenPreview, String> {
    use cdk::nuts::Token;
    use std::str::FromStr;
    let token_string = sanitize_and_validate_token(&token_string)?;
    let token =
        Token::from_str(&token_string).map_err(|e| format!("Failed to parse token: {}", e))?;
    let multi_wallet = cashu_cdk_bridge::MULTI_WALLET
        .read()
        .as_ref()
        .ok_or("Wallet not initialized")?
        .clone();
    let token_data = multi_wallet
        .get_token_data(&token)
        .await
        .map_err(|e| format!("Failed to get token data: {}", e))?;
    let value: u64 = token_data.proofs.iter().map(|p| u64::from(p.amount)).sum();
    let unit = token
        .unit()
        .map(|u| u.to_string())
        .unwrap_or_else(|| "sat".to_string());
    let memo = token_data.memo.map(|m| {
        if m.len() > 256 {
            let mut end = 0;
            for (i, c) in m.char_indices() {
                let char_end = i + c.len_utf8();
                if char_end > 253 {
                    break;
                }
                end = char_end;
            }
            format!("{}...", &m[..end])
        } else {
            m
        }
    });
    let mint_url_str = token_data.mint_url.to_string();
    let is_new_mint = !cashu_cdk_bridge::has_mint(&mint_url_str).await;
    let p2pk_locked = {
        let mut our_pubkeys: Vec<cdk::nuts::PublicKey> = Vec::new();
        if let Some(pk) = crate::stores::auth_store::get_pubkey()
            .and_then(|pk| super::internal::nostr_pubkey_to_cdk_pubkey(&pk).ok())
        {
            our_pubkeys.push(pk);
        }
        if let Some(wallet_privkey) = super::signals::WALLET_STATE
            .read()
            .as_ref()
            .and_then(|w| w.privkey.clone())
            && let Ok(sk) = cdk::nuts::SecretKey::from_hex(&wallet_privkey) {
                our_pubkeys.push(sk.public_key());
            }
        token_data
            .proofs
            .first()
            .and_then(|proof| {
                use cdk::nuts::SpendingConditions;
                let conditions: Option<SpendingConditions> = (&proof.secret).try_into().ok();
                let has_p2bk = proof.p2pk_e.is_some();
                conditions.and_then(|c| {
                    c.pubkeys()
                        .and_then(|pks| pks.first().cloned())
                        .map(|pk| {
                            let pk_hex = pk.to_hex();
                            let is_ours = our_pubkeys.iter().any(|ours| ours.to_hex() == pk_hex);
                            P2PKLockInfo {
                                lock_pubkey_hex: pk_hex,
                                is_ours,
                                is_p2bk: has_p2bk,
                            }
                        })
                })
            })
    };
    let p2pk_locked = match p2pk_locked {
        Some(ref info) if !info.is_ours && info.is_p2bk => {
            let signing_keys = collect_p2pk_signing_keys().await;
            let blinded_pubkey = cdk::nuts::PublicKey::from_hex(&info.lock_pubkey_hex).ok();
            let ephemeral_key = token_data.proofs.first().and_then(|p| p.p2pk_e);
            let is_p2bk_ours = match (blinded_pubkey, ephemeral_key) {
                (Some(bp), Some(ek)) => signing_keys.iter().any(|sk| {
                    cdk::nuts::nut28::ecdh_kdf(sk, &ek, 0)
                        .ok()
                        .and_then(|r| cdk::nuts::nut28::blind_public_key(&sk.public_key(), &r).ok())
                        .is_some_and(|computed| computed.to_hex() == bp.to_hex())
                }),
                _ => false,
            };
            if is_p2bk_ours {
                Some(P2PKLockInfo {
                    is_ours: true,
                    ..info.clone()
                })
            } else {
                p2pk_locked
            }
        }
        _ => p2pk_locked,
    };
    Ok(TokenPreview {
        mint_url: mint_url_str,
        value,
        unit,
        memo,
        redeem_fee: token_data.redeem_fee.map(u64::from),
        proof_count: token_data.proofs.len(),
        is_new_mint,
        p2pk_locked,
    })
}
/// Receive ecash from a token string (default options - no DLEQ verification)
pub async fn receive_tokens(token_string: String) -> Result<u64, String> {
    receive_tokens_with_options(token_string, ReceiveTokensOptions::default()).await
}
/// Receive ecash from a token string with options
///
/// DLEQ verification (NUT-12) is always attempted with soft-fail:
/// - Valid signatures: logged, receive continues
/// - No DLEQ proofs: logged, receive continues (mint may not support NUT-12)
/// - Invalid signatures: receive is rejected (token may be tampered with)
pub async fn receive_tokens_with_options(
    token_string: String,
    options: ReceiveTokensOptions,
) -> Result<u64, String> {
    use cdk::nuts::Token;
    use cdk::wallet::ReceiveOptions;
    use std::str::FromStr;
    log::info!("Receiving token...");
    let token_string = sanitize_and_validate_token(&token_string)?;
    log::info!(
        "Token string length: {}, starts with: {}",
        token_string.len(),
        token_string.chars().take(10).collect::<String>()
    );
    if token_string.chars().any(|c| c.is_control()) {
        log::warn!("Token contains control characters");
        return Err(
            "Token contains invalid control characters. Please copy the token again.".to_string(),
        );
    }
    let base64_part = if token_string.starts_with("cashuA") || token_string.starts_with("cashuB") {
        &token_string[6..]
    } else {
        ""
    };
    log::info!(
        "Base64 portion length: {}, last 20 chars: {}",
        base64_part.len(),
        base64_part
            .chars()
            .rev()
            .take(20)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>()
    );
    let remainder = base64_part.len() % 4;
    let token_to_parse = if remainder != 0 {
        log::warn!(
            "Base64 portion length {} is not a multiple of 4. Remainder: {}",
            base64_part.len(),
            remainder
        );
        if remainder == 2 || remainder == 3 {
            let padding_needed = 4 - remainder;
            log::warn!(
                "Auto-correcting malformed token: adding {} padding character(s)",
                padding_needed
            );
            format!("{}{}", token_string, "=".repeat(padding_needed))
        } else {
            token_string.clone()
        }
    } else {
        token_string.clone()
    };
    let token = Token::from_str(&token_to_parse)
        .map_err(|e| {
            log::error!("Token parse error: {:?}", e);
            let error_str = e.to_string();
            if error_str.contains("6-bit remainder")
                || error_str.contains("InvalidLength")
            {
                return format!(
                    "Token appears to be incomplete or corrupted (base64 length: {}, remainder: {}). Please ensure you copied the entire token.",
                    base64_part.len(),
                    remainder,
                );
            } else if error_str.contains("InvalidByte") {
                return "Token contains invalid characters. Please copy the token again carefully."
                    .to_string();
            }
            format!("Invalid token format: {}", e)
        })?;
    if token_to_parse != token_string {
        log::info!("Successfully parsed token after adding padding!");
    }
    let mint_url = normalize_mint_url(
        &token
            .mint_url()
            .map_err(|e| format!("Failed to get mint URL: {}", e))?
            .to_string(),
    );
    log::info!("Token from mint: {}", mint_url);
    // Counterparty-chosen mint: the receive path is the one place where the
    // SENDER picks the mint URL (via the token they hand us), so an unknown
    // mint must pass the same checks as the manual add flow (HTTPS +
    // NUT-04/05) before it enters the wallet. Validated here — at the entry,
    // before `create_ephemeral_wallet` — because the validation fetch itself
    // routes through `create_ephemeral_wallet` → `get_or_create_wallet`
    // (validating there would recurse). Known mints were validated when
    // first added; skip them so receives don't re-fetch mint info.
    let was_new_mint = !super::mint_mgmt::get_mints()
        .iter()
        .any(|m| super::utils::mint_matches(m, &mint_url));
    if !cashu_cdk_bridge::has_mint(&mint_url).await {
        super::mint_mgmt::validate_mint_for_wallet(&mint_url).await?;
    }
    let _lock_guard = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    let wallet = create_ephemeral_wallet(&mint_url, vec![]).await?;
    match super::keyset::wallet_keyset_infos(&wallet).await {
        Ok(keysets) => {
            if let Ok(proofs) = token.proofs(&keysets)
                && let Some(first_proof) = proofs.first() {
                    let keyset_id = first_proof.keyset_id;
                    if let Some(keyset_info) = keysets.iter().find(|k| k.id == keyset_id) {
                        if !keyset_info.active {
                            log::info!(
                                "Token uses inactive keyset {} - will be migrated to active keyset during receive",
                                keyset_id
                            );
                        }
                    } else {
                        log::warn!("Keyset {} not found on mint {}", keyset_id, mint_url);
                    }
                }
        }
        Err(e) => {
            log::debug!("Could not fetch keysets to verify status: {}", e);
        }
    }

    let p2pk_signing_keys = collect_p2pk_signing_keys().await;
    log::debug!(
        "Using {} P2PK signing keys for receive",
        p2pk_signing_keys.len()
    );
    if log::log_enabled!(log::Level::Debug)
        && let Ok(keysets) = super::keyset::wallet_keyset_infos(&wallet).await
            && let Ok(proofs) = token.proofs(&keysets) {
                for proof in &proofs {
                    use cdk::nuts::SpendingConditions;
                    let spending_conditions: Option<SpendingConditions> =
                        (&proof.secret).try_into().ok();
                    if let Some(conditions) = spending_conditions
                        && let Some(pubkeys) = conditions.pubkeys() {
                            for pubkey in pubkeys {
                                log::debug!(
                                    "Token P2PK locked to pubkey: {}",
                                    hex::encode(pubkey.x_only_public_key().serialize())
                                );
                            }
                        }
                }
            }
    if !options.preimages.is_empty() {
        log::info!(
            "Using {} HTLC preimages for receive (NUT-14)",
            options.preimages.len()
        );
    }
    let pre_receive_secrets: std::collections::HashSet<String> = wallet
        .get_unspent_proofs()
        .await
        .map(|ps| ps.into_iter().map(|p| p.secret.to_string()).collect())
        .unwrap_or_default();
    let receive_opts = ReceiveOptions {
        p2pk_signing_keys,
        preimages: options.preimages.clone(),
        ..Default::default()
    };
    let amount_received = match wallet.receive(&token_to_parse, receive_opts).await {
        Ok(amount) => amount,
        Err(e) => {
            if is_token_pending_error(&e) {
                log::warn!("Token is currently pending at the mint: {}", e);
                return Err(
                    "This token is currently pending at the mint (another redemption may be in progress). Please wait a moment and try again.".to_string()
                );
            }
            if is_token_already_spent_error(&e) {
                log::warn!("Token already spent or redeemed, checking for spent proofs in wallet");
                match cleanup_spent_proofs_internal(&mint_url).await {
                    Ok((cleaned_count, cleaned_amount)) if cleaned_count > 0 => {
                        log::info!(
                            "Cleaned up {} spent proofs worth {} sats",
                            cleaned_count,
                            cleaned_amount
                        );
                        return Err(
                            format!(
                                "This token has already been spent. However, we cleaned up {} spent proofs ({} sats) from your wallet.",
                                cleaned_count,
                                cleaned_amount,
                            ),
                        );
                    }
                    Ok(_) => {
                        return Err(
                            "This token has already been spent and cannot be redeemed.".to_string()
                        );
                    }
                    Err(cleanup_err) => {
                        log::error!("Cleanup failed: {}", cleanup_err);
                        return Err(
                            "This token has already been spent and cannot be redeemed.".to_string()
                        );
                    }
                }
            }
            if is_p2pk_unlock_error(&e) {
                log::warn!("P2PK unlock failed: {}", e);
                return Err(
                    "This token is locked to a different key. You don't have the private key to unlock it.".to_string()
                );
            }
            return Err(format!("Failed to receive token: {}", e));
        }
    };
    log::info!("Received {} sats", u64::from(amount_received));
    let all_unspent_proofs = wallet
        .get_unspent_proofs()
        .await
        .map_err(|e| format!("Failed to get proofs: {}", e))?;
    // Publish ONLY newly received proofs so we never duplicate pre-existing
    // unspent proofs across multiple NIP-60 kind-7375 token events.
    let new_proofs: Vec<_> = all_unspent_proofs
        .into_iter()
        .filter(|p| !pre_receive_secrets.contains(&p.secret.to_string()))
        .collect();
    // If this token introduced a newly trusted mint, add it to WALLET_STATE.mints
    // and publish an updated NIP-60 kind:17375 wallet snapshot so other devices
    // discover the new mint too.
    if was_new_mint
        && let Err(e) = super::mint_mgmt::register_received_mint_in_wallet_state(&mint_url).await
    {
        log::warn!(
            "Received tokens from new mint {} but failed to update kind:17375 wallet list: {}",
            mint_url,
            e
        );
    }
    let proof_data: Vec<ProofData> = new_proofs.iter().map(cdk_proof_to_proof_data).collect();
    // Never abort after `wallet.receive()` already claimed the proofs at the mint:
    // if NIP-60 publishing fails, record a local `pending_*` token event so balance
    // updates immediately and orphan sync retries NIP-60 publication.
    let event_id = match super::events::publish_token_event(
        &mint_url,
        "sat",
        &proof_data,
        vec![],
        None,
    )
    .await
    {
        Ok(id) => {
            log::info!("Queued token event: {}", id);
            id
        }
        Err(e) => {
            log::warn!(
                "Received {} sats at {} but NIP-60 token publish failed ({}); recording local pending placeholder for orphan sync",
                u64::from(amount_received),
                mint_url,
                e
            );
            format!("pending_{}", uuid::Uuid::new_v4())
        }
    };
    {
        let store = WALLET_TOKENS.resolve();
        let mut data = store.data();
        let mut tokens = data.write();
        tokens.push(TokenData {
            event_id: event_id.clone(),
            mint: mint_url.clone(),
            unit: "sat".to_string(),
            proofs: proof_data.clone(),
            created_at: crate::platform::timestamp::now_secs(),
        });
        register_proofs_in_event_map(&event_id, &proof_data);
        super::signals::update_wallet_balances();
        log::info!("Updated balance after receive");
    }
    let amount = u64::from(amount_received);
    if !event_id.starts_with("pending_")
        && let Err(e) =
            super::events::create_history_event("in", amount, vec![event_id.clone()], vec![]).await
    {
        log::error!("Failed to create history event: {}", e);
    }
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state_for_mint(&mint_url).await {
        log::warn!("Failed to sync WalletRepository state after receive: {}", e);
    }
    Ok(amount)
}

/// Receive pre-witnessed CDK [`Proof`](cdk::nuts::Proof)s into the wallet using
/// additional P2PK signing keys (e.g. a Mostro trade secret key to complete a
/// 2-of-3 Cashu escrow swap alongside the counterparty's or daemon's witness
/// signature, or post-locktime seller recovery).
#[cfg_attr(not(feature = "mostro"), allow(dead_code))]
pub async fn receive_proofs_with_extra_keys(
    mint_url: &str,
    cdk_proofs: Vec<cdk::nuts::Proof>,
    extra_signing_keys: Vec<cdk::nuts::SecretKey>,
    memo: Option<String>,
) -> Result<u64, String> {
    let mint_url = normalize_mint_url(mint_url);
    let was_new_mint = !super::mint_mgmt::get_mints()
        .iter()
        .any(|m| super::utils::mint_matches(m, &mint_url));
    if !cashu_cdk_bridge::has_mint(&mint_url).await {
        super::mint_mgmt::validate_mint_for_wallet(&mint_url).await?;
    }
    let _lock_guard = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    let wallet = create_ephemeral_wallet(&mint_url, vec![]).await?;
    let pre_receive_secrets: std::collections::HashSet<String> = wallet
        .get_unspent_proofs()
        .await
        .map(|ps| ps.into_iter().map(|p| p.secret.to_string()).collect())
        .unwrap_or_default();

    let mut p2pk_signing_keys = collect_p2pk_signing_keys().await;
    p2pk_signing_keys.extend(extra_signing_keys);
    let receive_opts = cdk::wallet::ReceiveOptions {
        p2pk_signing_keys,
        ..Default::default()
    };
    let amount_received = wallet
        .receive_proofs(cdk_proofs, receive_opts, memo, None)
        .await
        .map_err(|e| format!("Failed to sweep Cashu escrow proofs: {e}"))?;
    let amount = u64::from(amount_received);

    let all_unspent_proofs = wallet
        .get_unspent_proofs()
        .await
        .map_err(|e| format!("Failed to read swept proofs: {e}"))?;
    let new_proofs: Vec<ProofData> = all_unspent_proofs
        .iter()
        .filter(|p| !pre_receive_secrets.contains(&p.secret.to_string()))
        .map(cdk_proof_to_proof_data)
        .collect();
    if was_new_mint
        && let Err(e) = super::mint_mgmt::register_received_mint_in_wallet_state(&mint_url).await
    {
        log::warn!(
            "Swept escrow tokens from new mint {} but failed to update kind:17375 wallet list: {}",
            mint_url,
            e
        );
    }
    if !new_proofs.is_empty() {
        let event_id = match super::events::publish_token_event(
            &mint_url,
            "sat",
            &new_proofs,
            vec![],
            None,
        )
        .await
        {
            Ok(id) => id,
            Err(e) => {
                log::warn!("Cashu escrow sweep NIP-60 publish failed ({amount} sats): {e}");
                format!("pending_{}", uuid::Uuid::new_v4())
            }
        };
        {
            let store = WALLET_TOKENS.resolve();
            let mut data = store.data();
            let mut tokens = data.write();
            tokens.push(TokenData {
                event_id: event_id.clone(),
                mint: mint_url.clone(),
                unit: "sat".to_string(),
                proofs: new_proofs.clone(),
                created_at: crate::platform::timestamp::now_secs(),
            });
            register_proofs_in_event_map(&event_id, &new_proofs);
            super::signals::update_wallet_balances();
        }
        if !event_id.starts_with("pending_") {
            let _ =
                super::events::create_history_event("in", amount, vec![event_id], vec![]).await;
        }
    }
    let _ = cashu_cdk_bridge::sync_wallet_state_for_mint(&mint_url).await;
    Ok(amount)
}

/// Returns the seller's trusted Cashu mint URLs (NIP-61 nutzap mints if configured,
/// otherwise all active wallet mints).
#[cfg_attr(not(feature = "marketplace"), allow(dead_code))]
pub fn seller_accepted_cashu_mints() -> Vec<String> {
    if let Some(info) = super::MY_NUTZAP_INFO.peek().as_ref()
        && !info.mints.is_empty()
    {
        return info.mints.iter().map(|m| m.url.clone()).collect();
    }
    super::get_mints()
}

/// Fail-closed pre-redemption check for buyer-submitted Cashu ecash payment proofs.
///
/// Rejects unparseable tokens, non-`sat` units (such as `msat` or `usd`), any mint
/// not explicitly trusted by the seller, and underpaid tokens (`value < expected_sats`)
/// BEFORE calling `receive_tokens()` so underpaid tokens are never swapped/claimed.
#[cfg_attr(not(feature = "marketplace"), allow(dead_code))]
pub fn validate_seller_cashu_token_meta(
    token_str: &str,
    expected_sats: u64,
    accepted_mints: &[String],
) -> Result<(), String> {
    use cdk::nuts::{CurrencyUnit, Token};
    use std::str::FromStr;

    if accepted_mints.is_empty() {
        return Err("seller has no trusted Cashu mints configured".to_string());
    }
    let token = Token::from_str(token_str).map_err(|e| format!("invalid Cashu token: {e}"))?;
    let unit = token.unit().unwrap_or_default();
    if unit != CurrencyUnit::Sat {
        return Err(format!("unsupported Cashu unit '{unit}' (expected 'sat')"));
    }
    let mint_url = token
        .mint_url()
        .map_err(|e| format!("missing mint URL in Cashu token: {e}"))?
        .to_string();
    if !accepted_mints
        .iter()
        .any(|m| super::mint_matches(m, &mint_url))
    {
        return Err(format!("untrusted Cashu mint '{mint_url}'"));
    }
    let token_sats = u64::from(
        token
            .value()
            .map_err(|e| format!("invalid Cashu token amount: {e}"))?,
    );
    if token_sats < expected_sats {
        return Err(format!(
            "underpaid Cashu token ({token_sats} < expected {expected_sats} sats); left unswapped"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod seller_token_tests {
    use super::*;

    fn encode_test_cashu_token(
        mint_url: &str,
        unit: cdk::nuts::CurrencyUnit,
        amount: u64,
    ) -> String {
        use cdk::nuts::{Id, Proof, SecretKey, Token};
        use cdk::secret::Secret;
        use cdk::Amount;
        use std::str::FromStr;

        let keyset_id = Id::from_str("009a1f293253e41e").expect("valid keyset id");
        let c = SecretKey::generate().public_key();
        let proof = Proof::new(Amount::from(amount), keyset_id, Secret::generate(), c);
        let mint: cdk::mint_url::MintUrl = mint_url.parse().expect("valid mint url");
        Token::new(mint, vec![proof], None, unit).to_string()
    }

    #[test]
    fn cashu_shop_order_rejects_untrusted_mint_non_sat_unit_and_underpay() {
        let trusted = vec!["https://mint.example.com".to_string()];

        let ok_tok = encode_test_cashu_token(
            "https://mint.example.com/",
            cdk::nuts::CurrencyUnit::Sat,
            500,
        );
        assert!(validate_seller_cashu_token_meta(&ok_tok, 500, &trusted).is_ok());

        let underpay_err = validate_seller_cashu_token_meta(&ok_tok, 501, &trusted).unwrap_err();
        assert!(
            underpay_err.contains("underpaid") && underpay_err.contains("unswapped"),
            "unexpected error: {underpay_err}"
        );

        let evil_tok = encode_test_cashu_token(
            "https://evil-attacker-mint.example.net",
            cdk::nuts::CurrencyUnit::Sat,
            500,
        );
        let err = validate_seller_cashu_token_meta(&evil_tok, 500, &trusted).unwrap_err();
        assert!(err.contains("untrusted"), "unexpected error: {err}");

        let msat_tok = encode_test_cashu_token(
            "https://mint.example.com",
            cdk::nuts::CurrencyUnit::Msat,
            500,
        );
        let err = validate_seller_cashu_token_meta(&msat_tok, 500, &trusted).unwrap_err();
        assert!(err.contains("unsupported Cashu unit"), "unexpected error: {err}");

        let err = validate_seller_cashu_token_meta(&ok_tok, 500, &[]).unwrap_err();
        assert!(err.contains("no trusted Cashu mints"), "unexpected error: {err}");
    }
}
