//! Bitcoin Cash (`BCH`) self-custodial L1 wallet UI components (`/bchwallet`).
//!
//! 4-tab focused wallet shell mirroring `/scruplewallet`:
//! - **Home** (`home_tab.rs`): Profile BCH Tip Readiness card, UTXO consolidation hint, recent activity
//! - **Send & Receive** (`transfer_tab.rs`): CashAddr / BIP-21 send with local-only encrypted memos,
//!   byte-accurate multi-input fee preview, Send Max, fresh HD Receive QR, and WIF / CashStamp / External Seed sweep
//! - **Coins & Activity** (`activity_tab.rs`): Chronological history + Coin Control UTXOs with CashTokens quarantine & freeze
//! - **Settings** (`settings_tab.rs`): Nostr Tip Address 3-layer publish & interop writes, Fulcrum WSS server, Backup/Rescan/`xpub`, Legacy Wallet Sweep
//! - **In-Flight Strip** (`inflight_strip.rs`): Pending 0-conf sends, DSProof danger alerts, stranded tip receipt 1-click retry, legacy migration banners
//! - **QR Scanner** (`qr_scan_modal.rs`): Camera/image/paste router for BIP-21, bare CashAddr, raw WIF, and local CashStamp QR URLs

mod activity_tab;
mod balance_hero;
mod home_tab;
mod inflight_strip;
mod qr_scan_modal;
mod settings_tab;
mod setup_card;
mod transfer_tab;
mod workspace;

pub use activity_tab::BchActivityTab;
pub use balance_hero::BchBalanceHero;
pub use home_tab::BchHomeTab;
pub use inflight_strip::BchInFlightStrip;
pub use qr_scan_modal::BchQrScanModal;
pub use settings_tab::BchSettingsTab;
pub use setup_card::BchSetupCard;
pub use transfer_tab::BchTransferTab;
pub use workspace::{BchWalletTab, BchWalletWorkspace};

use std::fmt;

use dioxus::prelude::ReadableExt;
use nostrblue_protocol::bch_tips::{format_bch_number, parse_bch_to_sats};
use nostrblue_protocol::nip99_commerce::{format_int_commas, format_market_price_compact};
use zeroize::Zeroizing;

use crate::services::payments::btc_price;
use crate::stores::bch::{BchDisplayUnit, LegacyTipWalletSweepOutcome};
use crate::stores::ui::settings_store::SETTINGS;

/// Cross-tab navigation & prefill intent emitted by Quick Actions, Scan QR, and Banners.
#[derive(Clone, PartialEq, Eq)]
pub enum BchPrefillAction {
    Send {
        address: Option<String>,
        amount_sats: Option<u64>,
        memo: Option<String>,
    },
    Receive,
    SweepWif {
        wif: Zeroizing<String>,
        from_stamp_qr: bool,
    },
}

impl fmt::Debug for BchPrefillAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Send {
                address,
                amount_sats,
                memo,
            } => f
                .debug_struct("Send")
                .field("address", address)
                .field("amount_sats", amount_sats)
                .field("memo", memo)
                .finish(),
            Self::Receive => f.write_str("Receive"),
            Self::SweepWif { from_stamp_qr, .. } => f
                .debug_struct("SweepWif")
                .field("wif", &"<redacted>")
                .field("from_stamp_qr", from_stamp_qr)
                .finish(),
        }
    }
}

/// Active user fiat currency preference (defaults to `"USD"`, reactive to settings changes).
pub fn active_fiat_currency() -> String {
    SETTINGS
        .read()
        .payments
        .display_currency
        .trim()
        .to_ascii_uppercase()
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .chars()
        .take(3)
        .collect::<String>()
        .pipe_non_empty("USD")
}

trait StrFallback {
    fn pipe_non_empty(self, fallback: &str) -> String;
}

impl StrFallback for String {
    fn pipe_non_empty(self, fallback: &str) -> String {
        if self.is_empty() {
            fallback.to_string()
        } else {
            self
        }
    }
}

/// Parse user-entered BCH (decimal) or integer sats into exact satoshis.
pub fn parse_bch_input_to_sats(raw: &str, in_bch: bool) -> Result<u64, String> {
    let trimmed = raw.trim().replace(',', "");
    if trimmed.is_empty() {
        return Err("Enter an amount".to_string());
    }
    if !in_bch {
        let sats = trimmed
            .parse::<u64>()
            .map_err(|_| "Enter a whole number of sats".to_string())?;
        if sats == 0 {
            return Err("Amount must be greater than 0 sats".to_string());
        }
        return Ok(sats);
    }
    let sats = parse_bch_to_sats(&trimmed)?;
    if sats == 0 {
        return Err("Amount must be greater than 0 BCH".to_string());
    }
    Ok(sats)
}

/// Format an amount in the user's selected display unit (`BCH` or `sats`).
pub fn format_bch_unit(sats: u64, unit: BchDisplayUnit) -> String {
    match unit {
        BchDisplayUnit::Bch => format!("{} BCH", format_bch_number(sats)),
        BchDisplayUnit::Sats => format!("{} sats", format_int_commas(sats)),
    }
}

/// Complementary subtitle formatting (shows sats when primary is BCH and vice versa).
pub fn format_bch_alt(sats: u64, unit: BchDisplayUnit) -> String {
    match unit {
        BchDisplayUnit::Bch => format!("{} sats", format_int_commas(sats)),
        BchDisplayUnit::Sats => format!("{} BCH", format_bch_number(sats)),
    }
}

/// Format fiat equivalent for a BCH satoshi amount using live `BCH_PRICES`, if available.
pub fn format_bch_fiat(sats: u64) -> Option<String> {
    let currency = active_fiat_currency();
    let val = btc_price::bch_sats_to_fiat(sats, &currency)?;
    Some(format_market_price_compact(val, &currency))
}

/// Group the payload part of a CashAddr into 4-character visual chunks for send confirmation review.
pub fn group_cashaddr_4(addr: &str) -> String {
    let (prefix, body) = match addr.split_once(':') {
        Some((p, b)) => (format!("{p}:"), b),
        None => (String::new(), addr),
    };
    let grouped: String = body
        .as_bytes()
        .chunks(4)
        .filter_map(|c| std::str::from_utf8(c).ok())
        .collect::<Vec<_>>()
        .join(" ");
    format!("{prefix} {grouped}").trim().to_string()
}

/// Truncate long hashes / CashAddrs cleanly in the middle for compact rows.
pub fn truncate_mid(s: &str, head: usize, tail: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= head + tail + 1 {
        return s.to_string();
    }
    let left: String = chars[..head].iter().collect();
    let right: String = chars[chars.len().saturating_sub(tail)..].iter().collect();
    format!("{left}…{right}")
}

/// Format a human-readable confirmation notice for a completed legacy tip-wallet sweep/check.
pub fn format_legacy_sweep_outcome(
    outcome: &LegacyTipWalletSweepOutcome,
    unit: BchDisplayUnit,
) -> String {
    match outcome {
        LegacyTipWalletSweepOutcome::Swept {
            result,
            tombstoned_on_relays,
            tombstone_warning,
        } => {
            let base = format!(
                "Swept {} from legacy Nostr tip wallet (tx {})",
                format_bch_unit(result.amount_sats, unit),
                truncate_mid(&result.txid, 10, 8)
            );
            if let Some(warn) = tombstone_warning {
                format!("{base}! {warn}")
            } else if *tombstoned_on_relays {
                format!("{base} and tombstoned the old relay backup!")
            } else {
                format!("{base}!")
            }
        }
        LegacyTipWalletSweepOutcome::Empty {
            had_unspendable_dust,
            tombstoned_on_relays,
            tombstone_warning,
        } => {
            let base = if *had_unspendable_dust {
                "Legacy Nostr BCH tip wallet has only unspendable dust (below the 546-sat dust floor after fees)"
            } else {
                "Legacy Nostr BCH tip wallet has 0 balance"
            };
            if let Some(warn) = tombstone_warning {
                format!("{base}. {warn}")
            } else if *tombstoned_on_relays {
                format!("{base} — old relay backup tombstoned and warning cleared.")
            } else {
                format!(
                    "{base} — warning dismissed. (Relay backup left intact; you can tombstone it anytime from Settings.)"
                )
            }
        }
        LegacyTipWalletSweepOutcome::AlreadyRemoved => {
            "Legacy Nostr BCH tip wallet backup was already tombstoned — warning cleared."
                .to_string()
        }
    }
}
