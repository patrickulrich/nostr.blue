//! Shared multi-currency wallet UI primitives used across `/wallet` and
//! embeddable wallet workspaces (`Spark`, `Cashu`, `NWC`, `CLINK`, `BCH`, `Scruple`).

pub mod amount_input;
pub mod contact_picker;
pub mod receipt_sheet;
pub mod review_modal;

pub use amount_input::{AmountAsset, WalletAmountInput};
pub use contact_picker::{WalletContactCandidate, WalletContactPicker};
pub use receipt_sheet::{TxReceiptDetails, TxReceiptSheet};
pub use review_modal::{PreSendReviewDetails, PreSendReviewModal};

use dioxus::prelude::ReadableExt;
use nostrblue_protocol::nip99_commerce::format_market_price_compact;

use crate::services::payments::btc_price;
use crate::stores::ui::settings_store::{AppSettingsStoreExt, SETTINGS};

/// Reactively read whether the user has enabled wallet balance privacy masking.
pub fn is_balance_hidden() -> bool {
    SETTINGS.resolve().payments().read().hide_wallet_balances
}

/// Mask a formatted balance string as `"••••"` when `hidden` is true.
pub fn mask_if_hidden(hidden: bool, value: impl Into<String>) -> String {
    if hidden {
        "••••".to_string()
    } else {
        value.into()
    }
}

/// Active 3-letter uppercase display fiat currency (reactive).
pub fn active_fiat_currency_reactive() -> String {
    let raw: String = SETTINGS
        .resolve()
        .payments()
        .read()
        .display_currency
        .trim()
        .to_ascii_uppercase()
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .take(3)
        .collect();
    if raw.is_empty() {
        "USD".to_string()
    } else {
        raw
    }
}

/// Format a BTC satoshi amount in the active display fiat currency using `btc_price`.
pub fn format_btc_fiat_reactive(sats: u64) -> Option<String> {
    let currency = active_fiat_currency_reactive();
    let val = btc_price::sats_to_fiat(sats, &currency)?;
    Some(format_market_price_compact(val, &currency))
}

/// Format a BCH satoshi amount in the active display fiat currency using `btc_price`.
pub fn format_bch_fiat_reactive(sats: u64) -> Option<String> {
    let currency = active_fiat_currency_reactive();
    let val = btc_price::bch_sats_to_fiat(sats, &currency)?;
    Some(format_market_price_compact(val, &currency))
}

/// Compact relative timestamp label for activity rows and receipts.
pub fn format_relative_timestamp(ts: u64) -> String {
    if ts == 0 {
        return "Just now".to_string();
    }
    let now = crate::platform::timestamp::now_secs();
    let delta = now.saturating_sub(ts);
    if delta < 60 {
        "Just now".to_string()
    } else if delta < 3600 {
        format!("{}m ago", delta / 60)
    } else if delta < 86_400 {
        format!("{}h ago", delta / 3600)
    } else {
        format!("{}d ago", delta / 86_400)
    }
}

/// Truncate long identifiers (hashes, invoices, pubkeys, pointers) cleanly in the middle.
pub fn truncate_middle(s: &str, head: usize, tail: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= head + tail + 1 {
        return s.to_string();
    }
    let left: String = chars[..head].iter().collect();
    let right: String = chars[chars.len().saturating_sub(tail)..].iter().collect();
    format!("{left}…{right}")
}

/// Returns `true` if `raw` (with optional `lightning:` prefix) parses as a
/// Lightning Address (`user@domain`) or Bech32 LNURL (`lnurl1…`).
pub fn is_lnurl_or_lightning_address(raw: &str) -> bool {
    let cleaned = nostrblue_protocol::nips::spark_uri::strip_lightning_uri_prefix(raw).trim();
    if cleaned.is_empty() {
        return false;
    }
    if cleaned.contains('@') {
        return nostrblue_core::services::payments::lnurl::lud16_to_url(cleaned).is_ok();
    }
    let lower = cleaned.to_ascii_lowercase();
    lower.starts_with("lnurl1")
        && nostrblue_core::services::payments::lnurl::decode_lud06(&lower).is_ok()
}

/// Resolve a Lightning Address (`user@domain`) or Bech32 LNURL (`lnurl1…`) into
/// a validated fixed-amount mainnet BOLT11 invoice for `amount_sats`.
pub async fn resolve_lnurl_or_lud16_invoice(
    raw: &str,
    amount_sats: u64,
) -> Result<String, String> {
    use nostrblue_core::services::payments::lnurl;

    if amount_sats == 0 {
        return Err("Enter a positive amount in sats.".to_string());
    }
    let cleaned = nostrblue_protocol::nips::spark_uri::strip_lightning_uri_prefix(raw).trim();
    let endpoint_url = if cleaned.contains('@') {
        lnurl::lud16_to_url(cleaned).map_err(|e| e.to_string())?
    } else {
        let lower = cleaned.to_ascii_lowercase();
        if !lower.starts_with("lnurl1") {
            return Err("Expected a Lightning Address (user@domain) or LNURL (lnurl1…).".to_string());
        }
        lnurl::decode_lud06(&lower).map_err(|e| e.to_string())?
    };

    let pay_info = lnurl::fetch_lnurl_pay_info_simple(&endpoint_url)
        .await
        .map_err(|e| format!("LNURL lookup failed: {e}"))?;
    let amount_msats = amount_sats
        .checked_mul(1000)
        .ok_or_else(|| "Amount is too large.".to_string())?;
    if amount_msats < pay_info.min_sendable || amount_msats > pay_info.max_sendable {
        let min_sats = pay_info.min_sendable.div_ceil(1000).max(1);
        let max_sats = pay_info.max_sendable / 1000;
        return Err(format!(
            "Amount must be between {min_sats} and {max_sats} sats for this recipient."
        ));
    }
    let resp = lnurl::request_simple_invoice(&pay_info.callback, amount_msats, None)
        .await
        .map_err(|e| format!("Failed to fetch invoice from LNURL endpoint: {e}"))?;
    Ok(resp.pr)
}
