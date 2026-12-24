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

use nostrblue_protocol::scruple_tips::parse_xsl_to_grains;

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

/// Shorten a hex identifier or Bech32m address for compact UI badges.
pub fn truncate_mid(s: &str, head: usize, tail: usize) -> String {
    if s.len() <= head + tail + 3 {
        s.to_string()
    } else {
        format!("{}…{}", &s[..head], &s[s.len() - tail..])
    }
}
