//! Multi-asset payment denomination primitives (`PaymentAsset` & `AssetAmount`).
//!
//! Keeps satoshis (`BtcSats`) and Scruple grains (`ScrupleGrains`) strictly
//! separated at the type level across `WalletPaymentCoordinator`, `WalletRailPicker`,
//! `ZapModal`, and Marketplace checkout.

use nostrblue_protocol::nip99_commerce::{format_int_commas, format_sats_exact};
use serde::{Deserialize, Serialize};

/// Number of Scruple base units (`grains`) per `1 XSL` (`10^8`).
pub const GRAINS_PER_XSL: u64 = 100_000_000;

/// Supported settlement assets across built-in and external payment rails.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaymentAsset {
    /// Bitcoin / Lightning / Cashu settled in satoshis.
    #[default]
    BtcSats,
    /// Scruple (`XSL` / `℈`) settled in grains (`1 XSL = 100,000,000 grains`).
    ScrupleGrains,
    /// Bitcoin Cash (`BCH`) settled in satoshis (`1 BCH = 100,000,000 sats`).
    BchSats,
}

impl PaymentAsset {
    /// Detect the settlement asset for a NIP-99 / Marketplace currency code.
    #[cfg(feature = "marketplace")]
    pub fn from_currency_code(code: &str) -> Self {
        match code.trim().to_ascii_uppercase().as_str() {
            "XSL" | "GRAIN" | "GRAINS" => Self::ScrupleGrains,
            "BCH" | "BCH-SAT" | "BCH_SAT" => Self::BchSats,
            _ => Self::BtcSats,
        }
    }
}

/// Lossless integer amount tagged with its [`PaymentAsset`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AssetAmount {
    pub asset: PaymentAsset,
    pub minor_units: u64,
}

impl AssetAmount {
    pub const fn sats(sats: u64) -> Self {
        Self {
            asset: PaymentAsset::BtcSats,
            minor_units: sats,
        }
    }

    #[cfg(feature = "scruple")]
    pub const fn grains(grains: u64) -> Self {
        Self {
            asset: PaymentAsset::ScrupleGrains,
            minor_units: grains,
        }
    }

    #[cfg(feature = "bch")]
    pub const fn bch_sats(sats: u64) -> Self {
        Self {
            asset: PaymentAsset::BchSats,
            minor_units: sats,
        }
    }

    /// Exact human-readable formatting (`"1,250 sats"`, `"50,000 grains"`, `"1.25 XSL"`, `"0.01 BCH"`).
    pub fn format_exact(self) -> String {
        match self.asset {
            PaymentAsset::BtcSats => format_sats_exact(self.minor_units),
            PaymentAsset::ScrupleGrains => format_scruple_display(self.minor_units),
            PaymentAsset::BchSats => nostrblue_protocol::bch_tips::format_bch_auto(self.minor_units),
        }
    }
}

/// Format an integer Scruple `grains` amount losslessly in `XSL` (when `>= 1 XSL` or clean fractional)
/// or `grains` (for sub-0.001 XSL tips).
pub fn format_scruple_display(grains: u64) -> String {
    if grains == 0 {
        return "0 XSL".to_string();
    }
    if grains >= 100_000 {
        format!("{} XSL", format_grains_as_xsl(grains))
    } else if grains == 1 {
        "1 grain".to_string()
    } else {
        format!("{} grains", format_int_commas(grains))
    }
}

/// Lossless integer-only conversion of `grains` into trimmed decimal `XSL` (never uses floats).
pub fn format_grains_as_xsl(grains: u64) -> String {
    let whole = grains / GRAINS_PER_XSL;
    let frac = grains % GRAINS_PER_XSL;
    if frac == 0 {
        return format_int_commas(whole);
    }
    let frac_padded = format!("{frac:08}");
    let trimmed = frac_padded.trim_end_matches('0');
    format!("{}.{trimmed}", format_int_commas(whole))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lossless_grains_xsl_formatting() {
        assert_eq!(format_grains_as_xsl(0), "0");
        assert_eq!(format_grains_as_xsl(1), "0.00000001");
        assert_eq!(format_grains_as_xsl(100_000_000), "1");
        assert_eq!(format_grains_as_xsl(125_000_000), "1.25");
        assert_eq!(format_grains_as_xsl(1_000_000_000_001), "10,000.00000001");
        assert_eq!(AssetAmount::sats(2100).format_exact(), "2,100 sats");
        #[cfg(feature = "scruple")]
        {
            assert_eq!(AssetAmount::grains(50_000).format_exact(), "50,000 grains");
            assert_eq!(AssetAmount::grains(150_000_000).format_exact(), "1.5 XSL");
        }
    }

    #[cfg(feature = "marketplace")]
    #[test]
    fn asset_currency_detection() {
        assert_eq!(PaymentAsset::from_currency_code("XSL"), PaymentAsset::ScrupleGrains);
        assert_eq!(PaymentAsset::from_currency_code("grains"), PaymentAsset::ScrupleGrains);
        assert_eq!(PaymentAsset::from_currency_code("BCH"), PaymentAsset::BchSats);
        assert_eq!(PaymentAsset::from_currency_code("bch-sat"), PaymentAsset::BchSats);
        assert_eq!(PaymentAsset::from_currency_code("sats"), PaymentAsset::BtcSats);
        assert_eq!(PaymentAsset::from_currency_code("USD"), PaymentAsset::BtcSats);
    }
}
