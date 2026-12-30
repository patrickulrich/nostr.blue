//! Scruple (`℈` / `XSL`) flagship dual-layer wallet UI components.
//!
//! Organized around the calm two-pocket mental model:
//! - **Spending** (`spending_tab.rs`): instant private SIP-0002 eCash (`scashA...`)
//! - **Saving** (`saving_tab.rs`): self-custodial Scruple L1 on-chain HD wallet (`xsl1p...`)
//! - **Move** (`move_tab.rs`): 1-click Saving ↔ Spending bridge
//! - **Home** (`home_tab.rs`) + `inflight_strip.rs` + `balance_hero.rs`
//! - **Activity** (`activity_tab.rs`): unified chronological Spending + Saving + Tips ledger
//! - **Settings** (`settings_tab.rs`): Mints, Proof-of-Reserves, Nostr Tips, Electrum, Restore
//! - **QR Scanner** (`qr_scan_modal.rs`): universal camera/image/paste Scruple router

mod activity_tab;
mod animated_xslms_qr;
mod balance_hero;
mod home_tab;
mod htlc_create_panel;
mod htlc_invoice_modal;
mod inflight_strip;
mod move_tab;
mod multisig_cosign_qr_modal;
mod multisig_wizard_modal;
mod qr_scan_modal;
mod saving_tab;
mod scruplepay_modal;
mod settings_tab;
mod setup_card;
mod spending_tab;
mod subseed_banner;
mod subseed_modals;
mod workspace;

pub use activity_tab::ScrupleActivityTab;
pub use animated_xslms_qr::AnimatedXslmsQr;
pub use balance_hero::ScrupleBalanceHero;
pub use home_tab::ScrupleHomeTab;
pub use htlc_create_panel::HtlcCreatePanel;
pub use htlc_invoice_modal::HtlcInvoiceModal;
pub use inflight_strip::ScrupleInFlightStrip;
pub use move_tab::ScrupleMoveTab;
pub use multisig_cosign_qr_modal::{
    CosignQrModalMode, JoinQrModalMode, MultisigCosignQrModal, MultisigJoinQrModal,
    MultisigVaultQrModal,
};
pub use multisig_wizard_modal::MultisigVaultWizardModal;
pub use qr_scan_modal::ScrupleQrScanModal;
pub use saving_tab::ScrupleSavingTab;
pub use scruplepay_modal::ScruplePayCheckoutModal;
pub use settings_tab::ScrupleSettingsTab;
pub use setup_card::ScrupleSetupCard;
pub use spending_tab::ScrupleSpendingTab;
pub use subseed_banner::SubSeedBanner;
pub use subseed_modals::{SubSeedExportModal, SubSeedImportModal};
pub use workspace::{ScrupleWalletTab, ScrupleWalletWorkspace};

use nostrblue_protocol::nip99_commerce::format_int_commas;
use nostrblue_protocol::scruple_tips::{format_xsl_number, parse_xsl_to_grains};
use nostrblue_protocol::scruple_types::{
    clean_host_label, FederationBalance, DEFAULT_FEDERATION_NAME, DEFAULT_FEDERATION_URL,
};

use crate::stores::scruple::ScrupleDisplayUnit;

/// Cross-tab navigation & prefill intent emitted by Quick Actions, Scan QR, and Banners.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScruplePrefillAction {
    OpenSpendingSend,
    OpenSpendingReceive,
    ReceiveEcashToken(String),
    PayEcashRequest {
        fed_id: String,
        amount_grains: Option<u64>,
        mint_url: Option<String>,
        memo: Option<String>,
    },
    OpenScruplePayCheckout {
        origin: String,
        invoice_id: String,
        raw_url: String,
    },
    PayL1Request {
        address: String,
        amount_grains: Option<u64>,
        memo: Option<String>,
    },
    OpenMoveDeposit,
    OpenMoveWithdraw {
        fed_id: Option<String>,
        amount_grains: Option<u64>,
    },
    JoinMintUrl(String),
    HandleMultisigQr {
        raw_payload: String,
        kind: nostrblue_protocol::nips::scruple_multisig_qr::MultisigQrKind,
    },
    ImportSubSeedToken {
        raw_token: String,
    },
}

/// Parse a user-entered Scruple amount (in whole/decimal `XSL` or integer `grains`) into exact `grains`.
pub fn parse_scruple_input_to_grains(raw: &str, in_xsl: bool) -> Result<u64, String> {
    let trimmed = raw.trim().replace(',', "");
    if trimmed.is_empty() {
        return Err("Enter an amount".to_string());
    }
    if !in_xsl {
        let grains = trimmed
            .parse::<u64>()
            .map_err(|_| "Enter a whole number of grains".to_string())?;
        if grains == 0 {
            return Err("Amount must be greater than 0 grains".to_string());
        }
        return Ok(grains);
    }
    let total = parse_xsl_to_grains(raw)?;
    if total == 0 {
        return Err("Amount must be greater than 0".to_string());
    }
    Ok(total)
}

/// Format an amount in the user's selected display unit (`XSL` or `grains`).
pub fn format_scruple_unit(grains: u64, unit: ScrupleDisplayUnit) -> String {
    match unit {
        ScrupleDisplayUnit::Xsl => format!("{} XSL", format_xsl_number(grains)),
        ScrupleDisplayUnit::Grains => format!("{} gr", format_int_commas(grains)),
    }
}

/// Complementary subtitle formatting (shows grains when primary is XSL and vice versa).
pub fn format_scruple_alt(grains: u64, unit: ScrupleDisplayUnit) -> String {
    match unit {
        ScrupleDisplayUnit::Xsl => format!("{} grains", format_int_commas(grains)),
        ScrupleDisplayUnit::Grains => format!("{} XSL", format_xsl_number(grains)),
    }
}

/// Format a Bech32m Scruple address in 4-character visual verification groups for Confirm Send modals.
pub fn format_address_grouped(addr: &str) -> String {
    let cleaned = addr.trim();
    let chars: Vec<char> = cleaned.chars().collect();
    chars
        .chunks(4)
        .map(|chunk| chunk.iter().collect::<String>())
        .collect::<Vec<String>>()
        .join(" ")
}

/// Human-friendly display name for a joined federation.
pub fn federation_display_name(fed: &FederationBalance) -> String {
    if fed
        .guardian_urls
        .iter()
        .any(|u| u.eq_ignore_ascii_case(DEFAULT_FEDERATION_URL))
    {
        return DEFAULT_FEDERATION_NAME.to_string();
    }
    if let Some(first_url) = fed.guardian_urls.first() {
        let host = clean_host_label(first_url);
        if !host.is_empty() {
            return host;
        }
    }
    truncate_mid(&fed.federation_id, 8, 6)
}

/// Shorten a hex identifier or Bech32m address for compact UI badges.
pub fn truncate_mid(s: &str, head: usize, tail: usize) -> String {
    if s.len() <= head + tail + 3 {
        s.to_string()
    } else {
        format!("{}…{}", &s[..head], &s[s.len() - tail..])
    }
}
