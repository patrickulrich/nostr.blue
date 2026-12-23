//! Scruple (`℈` / `XSL`) dual-layer wallet UI components.

mod balance_hero;
mod bridge_tab;
mod ecash_tab;
mod onchain_tab;
mod setup_card;
mod tips_panel;

pub use balance_hero::ScrupleBalanceHero;
pub use bridge_tab::ScrupleBridgeTab;
pub use ecash_tab::ScrupleEcashTab;
pub use onchain_tab::ScrupleOnChainTab;
pub use setup_card::ScrupleSetupCard;
pub use tips_panel::ScrupleTipsPanel;

use nostrblue_protocol::scruple_tips::GRAINS_PER_XSL;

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
    if trimmed.starts_with('-') {
        return Err("Amount must be positive".to_string());
    }
    let (whole_str, frac_str) = match trimmed.split_once('.') {
        Some((w, f)) => (w, f),
        None => (trimmed.as_str(), ""),
    };
    if frac_str.len() > 8 {
        return Err("Scruple amounts support at most 8 decimal places (1 XSL = 100,000,000 grains)".to_string());
    }
    let whole: u64 = if whole_str.is_empty() {
        0
    } else {
        whole_str
            .parse::<u64>()
            .map_err(|_| "Invalid XSL amount".to_string())?
    };
    let frac: u64 = if frac_str.is_empty() {
        0
    } else {
        let mut padded = frac_str.to_string();
        while padded.len() < 8 {
            padded.push('0');
        }
        padded
            .parse::<u64>()
            .map_err(|_| "Invalid fractional XSL amount".to_string())?
    };
    let total = whole
        .checked_mul(GRAINS_PER_XSL)
        .and_then(|w| w.checked_add(frac))
        .ok_or_else(|| "Amount overflows u64 grains".to_string())?;
    if total == 0 {
        return Err("Amount must be greater than 0".to_string());
    }
    Ok(total)
}

/// Shorten a hex identifier or Bech32m address for compact UI badges.
pub fn truncate_mid(s: &str, head: usize, tail: usize) -> String {
    if s.len() <= head + tail + 3 {
        s.to_string()
    } else {
        format!("{}…{}", &s[..head], &s[s.len() - tail..])
    }
}
