//! Receive operations
//!
//! Functions for receiving ecash tokens with optional DLEQ verification.
use super::engine_client;
use super::internal::{
    cleanup_spent_proofs_internal, collect_p2pk_signing_keys_hex, is_p2pk_unlock_error,
    is_token_already_spent_error, is_token_pending_error, parse_cashu_p2pk_pubkey,
};
use super::proofs::{dto_to_proof_data, register_proofs_in_event_map};
use super::signals::{try_acquire_mint_lock, WALLET_TOKENS};
pub use super::types::ReceiveOptions as ReceiveTokensOptions;
use super::types::{ProofData, TokenData, WalletTokensStoreStoreExt};
use super::utils::{normalize_mint_url, sanitize_and_validate_token};
use crate::stores::cashu_cdk_bridge;
use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{
    canonicalize_escrow_mint_url, decode_cashu_token_offline, derive_cashu_compressed_pubkey_hex,
    derive_nutzap_p2pk_pubkey_hex, format_cashu_amount, is_auth_unit, normalize_cashu_unit,
    CashuCurrencyUnit, CashuWorkerRequest, CashuWorkerResponse,
};

/// Result summary for a received Cashu token (preserving its exact currency unit).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiveTokenSummary {
    pub amount: u64,
    pub unit: String,
    pub mint_url: String,
}

/// P2PK lock info extracted from token preview
#[derive(Clone, Debug, Default)]
pub struct P2PKLockInfo {
    pub lock_pubkey_hex: String,
    pub is_ours: bool,
    pub is_p2bk: bool,
}

/// Token preview data extracted via the Cashu engine.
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
    /// Estimated fee to redeem (if known)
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
/// Returns `(normalized_mint_url, gross_value_sats, unit_str, is_new_mint)`.
pub fn parse_token_summary_offline(
    token_string: &str,
) -> Result<(String, u64, String, bool), String> {
    let sanitized = sanitize_and_validate_token(token_string)?;
    let decoded = decode_cashu_token_offline(&sanitized)
        .map_err(|e| format!("Invalid Cashu token format: {}", e))?;
    let mint_url = normalize_mint_url(&decoded.mint_url);
    let unit = normalize_cashu_unit(decoded.unit.as_str());
    let is_new_mint = !super::mint_mgmt::get_mints()
        .iter()
        .any(|m| super::utils::mint_matches(m, &mint_url));
    Ok((mint_url, decoded.total_amount, unit, is_new_mint))
}

/// Preview a token without receiving it.
pub async fn preview_token(token_string: String) -> Result<TokenPreview, String> {
    let token_string = sanitize_and_validate_token(&token_string)?;
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        return Err("Wallet not initialized".to_string());
    }
    let mut our_pubkeys_hex: Vec<String> = Vec::new();
    if let Some(pk) = crate::stores::auth_store::get_pubkey()
        .and_then(|pk| parse_cashu_p2pk_pubkey(&pk).ok())
    {
        our_pubkeys_hex.push(pk);
    }
    if let Some(wallet_privkey) = super::signals::WALLET_STATE
        .peek()
        .as_ref()
        .and_then(|w| w.privkey.clone())
    {
        if let Ok(pk) = derive_cashu_compressed_pubkey_hex(&wallet_privkey) {
            our_pubkeys_hex.push(pk);
        }
        if let Ok(pk02) = derive_nutzap_p2pk_pubkey_hex(&wallet_privkey)
            && !our_pubkeys_hex.contains(&pk02)
        {
            our_pubkeys_hex.push(pk02);
        }
    }
    let signing_keys_hex = collect_p2pk_signing_keys_hex();
    let preview = match engine_client::call_cashu_engine_str(CashuWorkerRequest::PreviewToken {
        token_str: token_string,
        our_pubkeys_hex,
        signing_keys_hex,
    })
    .await?
    {
        CashuWorkerResponse::TokenPreview { preview } => preview,
        other => return Err(format!("Unexpected response previewing token: {other:?}")),
    };
    let memo = preview.memo.map(|m| {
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
    Ok(TokenPreview {
        mint_url: preview.mint_url,
        value: preview.value,
        unit: normalize_cashu_unit(&preview.unit),
        memo,
        redeem_fee: preview.redeem_fee,
        proof_count: preview.proof_count,
        is_new_mint: preview.is_new_mint,
        p2pk_locked: preview.p2pk_locked.map(|p| P2PKLockInfo {
            lock_pubkey_hex: p.lock_pubkey_hex,
            is_ours: p.is_ours,
            is_p2bk: p.is_p2bk,
        }),
    })
}

/// Build the Cashu engine RPC for receiving a token, forwarding `options.require_dleq`
/// into `verify_dleq`.
fn build_receive_token_request(
    token_str: String,
    signing_keys_hex: Vec<String>,
    options: &ReceiveTokensOptions,
) -> CashuWorkerRequest {
    CashuWorkerRequest::ReceiveToken {
        token_str,
        signing_keys_hex,
        preimages: options.preimages.clone(),
        verify_dleq: options.require_dleq,
    }
}

/// Receive ecash from a token string with default options (verifies DLEQ proofs
/// whenever present; does not reject tokens lacking DLEQ unless `require_dleq` is set).
pub async fn receive_tokens(token_string: String) -> Result<u64, String> {
    receive_tokens_with_details(token_string, ReceiveTokensOptions::default())
        .await
        .map(|summary| summary.amount)
}

/// Receive ecash from a token string with options.
pub async fn receive_tokens_with_options(
    token_string: String,
    options: ReceiveTokensOptions,
) -> Result<u64, String> {
    receive_tokens_with_details(token_string, options)
        .await
        .map(|summary| summary.amount)
}

/// Receive ecash from a token string with options and return its exact
/// `(amount, unit, mint_url)` summary.
pub async fn receive_tokens_with_details(
    token_string: String,
    options: ReceiveTokensOptions,
) -> Result<ReceiveTokenSummary, String> {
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
    let remainder = base64_part.len() % 4;
    let token_to_parse = if remainder == 2 || remainder == 3 {
        let padding_needed = 4 - remainder;
        log::warn!(
            "Auto-correcting malformed token: adding {} padding character(s)",
            padding_needed
        );
        format!("{}{}", token_string, "=".repeat(padding_needed))
    } else {
        token_string.clone()
    };
    let decoded = decode_cashu_token_offline(&token_to_parse).map_err(|e| {
        log::error!("Token parse error: {}", e);
        if e.contains("6-bit remainder") || e.contains("InvalidLength") {
            return format!(
                "Token appears to be incomplete or corrupted (base64 length: {}, remainder: {}). Please ensure you copied the entire token.",
                base64_part.len(),
                remainder,
            );
        } else if e.contains("InvalidByte") {
            return "Token contains invalid characters. Please copy the token again carefully."
                .to_string();
        }
        format!("Invalid token format: {}", e)
    })?;
    let decoded_unit = normalize_cashu_unit(decoded.unit.as_str());
    if is_auth_unit(&decoded_unit) {
        return Err("NUT-22 auth tokens cannot be redeemed into the spendable wallet".to_string());
    }
    let mint_url = normalize_mint_url(&decoded.mint_url);
    log::info!("Token from mint: {} (unit: {})", mint_url, decoded_unit);
    let was_new_mint = !super::mint_mgmt::get_mints()
        .iter()
        .any(|m| super::utils::mint_matches(m, &mint_url));
    if !cashu_cdk_bridge::has_mint(&mint_url).await {
        super::mint_mgmt::validate_mint_for_wallet(&mint_url).await?;
    }
    let _lock_guard = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    let signing_keys_hex = collect_p2pk_signing_keys_hex();
    log::debug!(
        "Using {} P2PK signing keys for receive",
        signing_keys_hex.len()
    );
    if !options.preimages.is_empty() {
        log::info!(
            "Using {} HTLC preimages for receive (NUT-14)",
            options.preimages.len()
        );
    }
    let receive_result = match engine_client::call_cashu_engine(build_receive_token_request(
        token_to_parse,
        signing_keys_hex,
        &options,
    ))
    .await
    {
        Ok(CashuWorkerResponse::ReceiveResult { result }) => result,
        Ok(other) => {
            return Err(format!("Unexpected response receiving token: {other:?}"));
        }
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
                        return Err(format!(
                            "This token has already been spent. However, we cleaned up {} spent proofs ({} sats) from your wallet.",
                            cleaned_count, cleaned_amount,
                        ));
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
            let lower_err = e.message.to_ascii_lowercase();
            if lower_err.contains("preimage") {
                log::warn!("HTLC preimage required: {}", e);
                return Err(
                    "This HTLC token requires a secret preimage to redeem before its locktime expires.".to_string()
                );
            }
            return Err(format!("Failed to receive token: {}", e));
        }
    };
    let amount = receive_result.amount;
    let unit = normalize_cashu_unit(&receive_result.unit);
    if is_auth_unit(&unit) {
        return Err("NUT-22 auth tokens cannot be added to the spendable wallet".to_string());
    }
    log::info!("Received {}", format_cashu_amount(amount, &unit));
    if was_new_mint
        && let Err(e) = super::mint_mgmt::register_received_mint_in_wallet_state(&mint_url).await
    {
        log::warn!(
            "Received tokens from new mint {} but failed to update kind:17375 wallet list: {}",
            mint_url,
            e
        );
    }
    let proof_data: Vec<ProofData> = receive_result
        .new_proofs
        .iter()
        .map(dto_to_proof_data)
        .collect();
    let event_id = match super::events::publish_token_event(
        &mint_url,
        &unit,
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
                "Received {} at {} but NIP-60 token publish failed ({}); recording local pending placeholder for orphan sync",
                format_cashu_amount(amount, &unit),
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
            unit: unit.clone(),
            proofs: proof_data.clone(),
            created_at: crate::platform::timestamp::now_secs(),
        });
    }
    // Drop WALLET_TOKENS write lock before updating derived balance signals.
    register_proofs_in_event_map(&event_id, &proof_data);
    super::signals::update_wallet_balances();
    log::info!("Updated balance after receive");
    if !event_id.starts_with("pending_")
        && let Err(e) = super::events::create_history_event_with_unit(
            "in",
            amount,
            &unit,
            vec![event_id.clone()],
            vec![],
        )
        .await
    {
        log::error!("Failed to create history event: {}", e);
    }
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state_for_mint(&mint_url).await {
        log::warn!("Failed to sync WalletRepository state after receive: {}", e);
    }
    Ok(ReceiveTokenSummary {
        amount,
        unit,
        mint_url,
    })
}

/// Offline fail-closed validation of a 2-of-3 Cashu escrow token prior to
/// mint auto-connect, engine swap, or NIP-60 mint registration (`P1-21`).
///
/// Enforces:
/// 1. Explicit `Sat` currency unit (rejects absent, `msat`, `usd`, etc.).
/// 2. Authorized trade mint binding (`canonicalize_escrow_mint_url(decoded.mint_url) == canonicalize_escrow_mint_url(mint_url_hint)`).
/// 3. Exact satoshi amount matching `expected_sats` when known (`Some(sats)` with `sats > 0`).
#[cfg_attr(not(feature = "mostro"), allow(dead_code))]
pub fn validate_escrow_sweep_token_offline(
    token_str: &str,
    mint_url_hint: Option<&str>,
    expected_sats: Option<u64>,
) -> Result<(String, u64), String> {
    let raw_hint = mint_url_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "Authorized trade Cashu mint URL is required before sweeping an escrow token."
                .to_string()
        })?;
    let expected_mint = canonicalize_escrow_mint_url(raw_hint)?;

    let decoded = decode_cashu_token_offline(token_str.trim())
        .map_err(|e| format!("Invalid Cashu escrow token: {e}"))?;
    if decoded.secrets.is_empty() {
        return Err("Cashu escrow token contains no proofs.".to_string());
    }
    if decoded.explicit_unit != Some(CashuCurrencyUnit::Sat) {
        return Err(format!(
            "Cashu escrow token must explicitly use unit 'sat' (got {:?}).",
            decoded.explicit_unit
        ));
    }
    let decoded_mint = canonicalize_escrow_mint_url(&decoded.mint_url)?;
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
    Ok((normalize_mint_url(&expected_mint), decoded.total_amount))
}

/// Sweep a 2-of-3 Cashu escrow token using counterparty/daemon witness signatures
/// and the user's Mostro trade secret key.
#[cfg_attr(not(feature = "mostro"), allow(dead_code))]
pub async fn sweep_escrow_token(
    token_str: String,
    external_sigs: Vec<(String, String)>,
    trade_secret_hex: String,
    mint_url_hint: Option<String>,
) -> Result<u64, String> {
    sweep_escrow_token_checked(
        token_str,
        external_sigs,
        trade_secret_hex,
        mint_url_hint,
        None,
    )
    .await
}

/// Sweep a 2-of-3 Cashu escrow token with strict offline mint, explicit `Sat`
/// unit, and optional exact `expected_sats` verification BEFORE mint
/// auto-connect or NIP-60 wallet registration (`P1-21`).
#[cfg_attr(not(feature = "mostro"), allow(dead_code))]
pub async fn sweep_escrow_token_checked(
    token_str: String,
    external_sigs: Vec<(String, String)>,
    trade_secret_hex: String,
    mint_url_hint: Option<String>,
    expected_sats: Option<u64>,
) -> Result<u64, String> {
    let (mint_url, _validated_sats) = validate_escrow_sweep_token_offline(
        &token_str,
        mint_url_hint.as_deref(),
        expected_sats,
    )?;
    let was_new_mint = !super::mint_mgmt::get_mints()
        .iter()
        .any(|m| super::utils::mint_matches(m, &mint_url));
    if !cashu_cdk_bridge::has_mint(&mint_url).await {
        super::mint_mgmt::validate_mint_for_wallet(&mint_url).await?;
    }
    let _lock_guard = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    let signing_keys_hex = collect_p2pk_signing_keys_hex();
    let res = match engine_client::call_cashu_engine_str(CashuWorkerRequest::SweepEscrowToken {
        token_str,
        external_sigs,
        trade_secret_hex,
        mint_url_hint: Some(mint_url.clone()),
        signing_keys_hex,
        expected_sats,
    })
    .await?
    {
        CashuWorkerResponse::ReceiveResult { result } => result,
        other => return Err(format!("Unexpected response sweeping escrow token: {other:?}")),
    };
    let amount = res.amount;
    let unit = normalize_cashu_unit(&res.unit);
    let new_proofs: Vec<ProofData> = res.new_proofs.iter().map(dto_to_proof_data).collect();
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
            &unit,
            &new_proofs,
            vec![],
            None,
        )
        .await
        {
            Ok(id) => id,
            Err(e) => {
                log::warn!("Cashu escrow sweep NIP-60 publish failed ({amount} {unit}): {e}");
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
                unit: unit.clone(),
                proofs: new_proofs.clone(),
                created_at: crate::platform::timestamp::now_secs(),
            });
        }
        register_proofs_in_event_map(&event_id, &new_proofs);
        super::signals::update_wallet_balances();
        if !event_id.starts_with("pending_") {
            let _ = super::events::create_history_event_with_unit(
                "in",
                amount,
                &unit,
                vec![event_id],
                vec![],
            )
            .await;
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
    if accepted_mints.is_empty() {
        return Err("seller has no trusted Cashu mints configured".to_string());
    }
    let decoded = decode_cashu_token_offline(token_str)
        .map_err(|e| format!("invalid Cashu token: {e}"))?;
    if decoded.unit != CashuCurrencyUnit::Sat {
        return Err(format!(
            "unsupported Cashu unit '{}' (expected 'sat')",
            decoded.unit
        ));
    }
    if !accepted_mints
        .iter()
        .any(|m| super::mint_matches(m, &decoded.mint_url))
    {
        return Err(format!("untrusted Cashu mint '{}'", decoded.mint_url));
    }
    if decoded.total_amount < expected_sats {
        return Err(format!(
            "underpaid Cashu token ({} < expected {expected_sats} sats); left unswapped",
            decoded.total_amount
        ));
    }
    Ok(())
}

#[cfg(test)]
mod seller_token_tests {
    use super::*;
    use base64::Engine;

    fn encode_test_cashu_token(mint_url: &str, unit: &str, amount: u64) -> String {
        let json = serde_json::json!({
            "token": [{
                "mint": mint_url,
                "proofs": [{
                    "id": "009a1f293253e41e",
                    "amount": amount,
                    "secret": "test-secret-seller-check",
                    "C": format!("02{}", "11".repeat(32)),
                }]
            }],
            "unit": unit,
        });
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&json).unwrap());
        format!("cashuA{encoded}")
    }

    #[test]
    fn cashu_shop_order_rejects_untrusted_mint_non_sat_unit_and_underpay() {
        let trusted = vec!["https://mint.example.com".to_string()];

        let ok_tok = encode_test_cashu_token("https://mint.example.com/", "sat", 500);
        assert!(validate_seller_cashu_token_meta(&ok_tok, 500, &trusted).is_ok());

        let underpay_err = validate_seller_cashu_token_meta(&ok_tok, 501, &trusted).unwrap_err();
        assert!(
            underpay_err.contains("underpaid") && underpay_err.contains("unswapped"),
            "unexpected error: {underpay_err}"
        );

        let evil_tok =
            encode_test_cashu_token("https://evil-attacker-mint.example.net", "sat", 500);
        let err = validate_seller_cashu_token_meta(&evil_tok, 500, &trusted).unwrap_err();
        assert!(err.contains("untrusted"), "unexpected error: {err}");

        let msat_tok = encode_test_cashu_token("https://mint.example.com", "msat", 500);
        let err = validate_seller_cashu_token_meta(&msat_tok, 500, &trusted).unwrap_err();
        assert!(
            err.contains("unsupported Cashu unit"),
            "unexpected error: {err}"
        );

        let err = validate_seller_cashu_token_meta(&ok_tok, 500, &[]).unwrap_err();
        assert!(
            err.contains("no trusted Cashu mints"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn receive_options_defaults_and_wires_require_dleq() {
        let default_opts = ReceiveTokensOptions::default();
        assert!(!default_opts.require_dleq);
        assert!(default_opts.preimages.is_empty());

        match build_receive_token_request("cashuAtok".to_string(), vec![], &default_opts) {
            CashuWorkerRequest::ReceiveToken {
                verify_dleq,
                preimages,
                ..
            } => {
                assert!(!verify_dleq);
                assert!(preimages.is_empty());
            }
            other => panic!("unexpected request variant: {other:?}"),
        }

        let strict_opts = ReceiveTokensOptions {
            preimages: vec!["aa".repeat(32)],
            require_dleq: true,
        };
        match build_receive_token_request(
            "cashuAtok".to_string(),
            vec!["11".repeat(32)],
            &strict_opts,
        ) {
            CashuWorkerRequest::ReceiveToken {
                verify_dleq,
                preimages,
                ..
            } => {
                assert!(verify_dleq);
                assert_eq!(preimages, vec!["aa".repeat(32)]);
            }
            other => panic!("unexpected request variant: {other:?}"),
        }
    }

    #[test]
    fn escrow_sweep_offline_validation_enforces_explicit_sat_mint_and_exact_amount() {
        let valid = encode_test_cashu_token("https://MINT.example.com:443/", "sat", 10_000);
        let (norm_mint, amt) = validate_escrow_sweep_token_offline(
            &valid,
            Some("https://mint.example.com"),
            Some(10_000),
        )
        .expect("matching mint, explicit sat, exact amount must pass");
        assert_eq!(norm_mint, "https://mint.example.com");
        assert_eq!(amt, 10_000);

        // Missing authorized mint hint fails closed.
        assert!(validate_escrow_sweep_token_offline(&valid, None, Some(10_000)).is_err());

        // Mismatched mint fails closed.
        assert!(
            validate_escrow_sweep_token_offline(
                &valid,
                Some("https://other-mint.example.com"),
                Some(10_000),
            )
            .is_err()
        );

        // Non-sat unit fails closed.
        let msat = encode_test_cashu_token("https://mint.example.com", "msat", 10_000);
        assert!(
            validate_escrow_sweep_token_offline(
                &msat,
                Some("https://mint.example.com"),
                Some(10_000),
            )
            .is_err()
        );

        // Absent unit (not explicitly "sat") fails closed.
        let no_unit_json = serde_json::json!({
            "token": [{
                "mint": "https://mint.example.com",
                "proofs": [{
                    "id": "009a1f293253e41e",
                    "amount": 10_000,
                    "secret": "test-secret-no-unit",
                    "C": format!("02{}", "11".repeat(32)),
                }]
            }]
        });
        let no_unit_tok = format!(
            "cashuA{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(&no_unit_json).unwrap())
        );
        assert!(
            validate_escrow_sweep_token_offline(
                &no_unit_tok,
                Some("https://mint.example.com"),
                Some(10_000),
            )
            .is_err()
        );

        // Amount mismatch (underpaid or overpaid) fails closed when expected_sats is known.
        assert!(
            validate_escrow_sweep_token_offline(
                &valid,
                Some("https://mint.example.com"),
                Some(10_001),
            )
            .is_err()
        );
        assert!(
            validate_escrow_sweep_token_offline(
                &valid,
                Some("https://mint.example.com"),
                Some(9_999),
            )
            .is_err()
        );
    }
}
