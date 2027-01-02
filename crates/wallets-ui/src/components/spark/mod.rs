//! Self-Custodial Spark Bitcoin Layer-2 & Lightning Wallet UI (`/sparkwallet`).
//!
//! 4-tab focused wallet shell:
//! - **Home** (`home_tab.rs`): Hosted Lightning Address (`user@breez.tips`) claim/copy/Nostr `lud16` sync, static Spark address, recent activity
//! - **Send & Receive** (`transfer_tab.rs`): Unified Send (BOLT11, Lightning Address, LNURL-pay/withdraw, Spark, Bitcoin L1 + quote-locked full-drain exit) & Receive (BOLT11 with live receive polling, Lightning Address, 0-fee Spark Invoice, Bitcoin L1 Deposit)
//! - **Activity** (`activity_tab.rs`): Filterable 3-state payment history (`Completed` / `Pending` / `Failed`) with token-safe decimal display, preimage copy, and mempool explorer links
//! - **Settings** (`settings_tab.rs`): Auto-load, Lightning Address management, Unified 24-Word vs Standalone Key switching/migration & legacy sweep, NIP-78 encrypted backup/restore, Privacy Mode, Leaf Optimization, Unilateral Exit Export, and Device-Local API Key Override
//! - **In-Flight Strip** (`inflight_strip.rs`): Active ops, auto-optimization banner, dismissible errors, unclaimed L1 deposit claim/refund
//! - **QR Scanner** (`qr_scan_modal.rs`): Camera/paste router for BOLT11, LNURL, Lightning Address, `spark:`, and Bitcoin L1 addresses

mod activity_tab;
mod balance_hero;
mod deposit_claim_modal;
mod home_tab;
mod inflight_strip;
mod qr_scan_modal;
mod settings_tab;
mod setup_card;
mod transfer_tab;
mod workspace;

pub use activity_tab::SparkActivityTab;
pub use balance_hero::SparkBalanceHero;
pub use deposit_claim_modal::SparkDepositClaimModal;
pub use home_tab::SparkHomeTab;
pub use inflight_strip::SparkInFlightStrip;
pub use qr_scan_modal::SparkQrScanModal;
pub use settings_tab::SparkSettingsTab;
pub use setup_card::SparkSetupCard;
pub use transfer_tab::SparkTransferTab;
pub use workspace::{SparkWalletTab, SparkWalletWorkspace};

use dioxus::prelude::ReadableExt;
use nostrblue_protocol::nip99_commerce::format_market_price_compact;

use crate::services::payments::btc_price;
use crate::stores::ui::settings_store::SETTINGS;

/// Cross-tab navigation & prefill intent emitted by BalanceHero quick actions and QR scanner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SparkPrefillAction {
    SendTo(Option<String>),
    Receive,
}

/// Active user fiat currency preference (defaults to `"USD"`).
pub fn active_fiat_currency() -> String {
    let raw: String = SETTINGS
        .peek()
        .payments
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

/// Format fiat equivalent for a BTC satoshi amount using live `BTC_PRICES`, if available.
pub fn format_btc_fiat(sats: u64) -> Option<String> {
    let currency = active_fiat_currency();
    let val = btc_price::sats_to_fiat(sats, &currency)?;
    Some(format_market_price_compact(val, &currency))
}

/// Truncate long hashes, invoices, or addresses cleanly in the middle.
pub fn truncate_mid(s: &str, head: usize, tail: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= head + tail + 1 {
        return s.to_string();
    }
    let left: String = chars[..head].iter().collect();
    let right: String = chars[chars.len().saturating_sub(tail)..].iter().collect();
    format!("{left}…{right}")
}

/// Format a unix timestamp (seconds) as a compact human-readable relative label.
pub fn format_relative_ts(ts: u64) -> String {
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
