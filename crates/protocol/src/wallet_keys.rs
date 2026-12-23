//! Unified BIP-39 Funding Key derivation registry & extensible multi-rail
//! payment catalog.
//!
//! `nostr.blue` stores a single per-account BIP-39 phrase (`funds_mnemonic`) in
//! platform secure storage (`FUNDS_SCHEMA_V2 = 2`). Every built-in self-custodial
//! wallet derives from a non-overlapping standard BIP-32/44/84/86/SLIP-44 path
//! so one recovery phrase covers today's wallets (Cashu, Mostro) and any future
//! coin/stablecoin rails a user chooses to enable later.

use serde::{Deserialize, Serialize};

/// Non-overlapping derivation paths rooted in the unified BIP-39 Funding Key.
pub mod derivation_paths {
    /// Cashu NUT-13 deterministic wallet seed uses the standard 64-byte BIP-39
    /// seed (`mnemonic.to_seed("")`) — preserved verbatim for compatibility.
    pub const CASHU_NUT13_SEED_SPEC: &str = "BIP-39 seed (NUT-13)";

    /// Cashu NIP-60/61 P2PK receiving key (existing, immutable).
    pub const CASHU_P2PK_PATH: &str = "m/44'/1237'/17375'/0/0";

    /// Mostro P2P trade identity & order keys prefix (existing, immutable).
    pub const MOSTRO_ACCOUNT_PREFIX: &str = "m/44'/1237'/38383'/0/{index}";

    /// Reserved future: On-chain Bitcoin Native SegWit (BIP-84).
    pub const FUTURE_BTC_SEGWIT_ACCOUNT: &str = "m/84'/0'/0'";

    /// Reserved future: On-chain Bitcoin Taproot (BIP-86).
    pub const FUTURE_BTC_TAPROOT_ACCOUNT: &str = "m/86'/0'/0'";

    /// Reserved future: EVM chains & stablecoins (USDC / USDT / ETH, BIP-44).
    pub const FUTURE_EVM_ACCOUNT: &str = "m/44'/60'/0'/0/0";

    /// Reserved future: Solana & SPL stablecoins (SLIP-10 Ed25519).
    pub const FUTURE_SOLANA_ACCOUNT: &str = "m/44'/501'/0'/0'";
}

/// Stable string IDs for payment rails persisted in `UserPrefsBlob`.
///
/// Stored as strings rather than a closed enum in preferences so newer rails
/// added on one device (or future coin modules) round-trip intact on older
/// versions or feature-restricted builds (e.g. Google Play).
pub mod rail_ids {
    pub const CASHU_DIRECT: &str = "cashu_direct";
    pub const CASHU_LIGHTNING: &str = "cashu_lightning";
    pub const NWC: &str = "nwc";
    pub const WEBLN: &str = "webln";
    pub const EXTERNAL_QR: &str = "external_qr";
    pub const NIP_A3_PAYTO: &str = "nip_a3_payto";
    pub const PAY_LATER: &str = "pay_later";

    // Reserved future funding-key-derived rails
    pub const BTC_ONCHAIN: &str = "btc_onchain";
    pub const EVM_STABLECOIN: &str = "evm_stablecoin";
    pub const SOLANA_STABLECOIN: &str = "solana_stablecoin";
}

/// Availability lifecycle for a payment rail in the Payments portal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaymentRailLifecycle {
    /// Implemented and usable (subject to build feature flags).
    Available,
    /// Derivation path reserved on the Unified Funding Key; module planned.
    Planned,
}

/// Category grouping for the `/settings/payments` portal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaymentRailCategory {
    BuiltInFundingKey,
    ExternalWallet,
    DirectAndInvoice,
    FutureAssets,
}

/// Static catalog entry describing one payment rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaymentRailSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub short_label: &'static str,
    pub description: &'static str,
    pub category: PaymentRailCategory,
    pub lifecycle: PaymentRailLifecycle,
    /// True when enabling this rail derives keys from the Unified BIP-39 Funding Key.
    pub uses_funding_key: bool,
    pub derivation_path: Option<&'static str>,
    pub supports_send: bool,
    pub supports_receive: bool,
}

/// Complete catalog of active and planned payment rails.
pub const PAYMENT_RAIL_CATALOG: &[PaymentRailSpec] = &[
    PaymentRailSpec {
        id: rail_ids::CASHU_DIRECT,
        label: "Cashu Ecash (Direct & P2PK)",
        short_label: "Cashu Direct",
        description: "Send instant, zero-routing-fee ecash tokens directly to merchants & nutzap recipients.",
        category: PaymentRailCategory::BuiltInFundingKey,
        lifecycle: PaymentRailLifecycle::Available,
        uses_funding_key: true,
        derivation_path: Some(derivation_paths::CASHU_P2PK_PATH),
        supports_send: true,
        supports_receive: true,
    },
    PaymentRailSpec {
        id: rail_ids::CASHU_LIGHTNING,
        label: "Cashu to Lightning (Melt)",
        short_label: "Cashu Lightning",
        description: "Pay any standard Lightning invoice by melting ecash from your Cashu mints.",
        category: PaymentRailCategory::BuiltInFundingKey,
        lifecycle: PaymentRailLifecycle::Available,
        uses_funding_key: true,
        derivation_path: Some(derivation_paths::CASHU_NUT13_SEED_SPEC),
        supports_send: true,
        supports_receive: false,
    },
    PaymentRailSpec {
        id: rail_ids::NWC,
        label: "Nostr Wallet Connect (NIP-47)",
        short_label: "NWC Lightning",
        description: "Connect Alby, Coinos, Primal, Mutiny, Zeus, or your own node for one-click Lightning payments.",
        category: PaymentRailCategory::ExternalWallet,
        lifecycle: PaymentRailLifecycle::Available,
        uses_funding_key: false,
        derivation_path: None,
        supports_send: true,
        supports_receive: true,
    },
    PaymentRailSpec {
        id: rail_ids::WEBLN,
        label: "WebLN Browser Extension",
        short_label: "WebLN",
        description: "Pay Lightning invoices via an installed WebLN browser extension.",
        category: PaymentRailCategory::ExternalWallet,
        lifecycle: PaymentRailLifecycle::Available,
        uses_funding_key: false,
        derivation_path: None,
        supports_send: true,
        supports_receive: false,
    },
    PaymentRailSpec {
        id: rail_ids::EXTERNAL_QR,
        label: "Bring Your Own Lightning (QR / Copy / App)",
        short_label: "QR / External Wallet",
        description: "Scan a QR code, copy a BOLT11 invoice, or hand off to an installed Lightning app.",
        category: PaymentRailCategory::DirectAndInvoice,
        lifecycle: PaymentRailLifecycle::Available,
        uses_funding_key: false,
        derivation_path: None,
        supports_send: true,
        supports_receive: true,
    },
    PaymentRailSpec {
        id: rail_ids::NIP_A3_PAYTO,
        label: "Multi-Asset Payment Targets (NIP-A3)",
        short_label: "NIP-A3 PayTo",
        description: "Use merchants' published Lightning, Bitcoin, BIP-353, and multi-currency payto targets.",
        category: PaymentRailCategory::DirectAndInvoice,
        lifecycle: PaymentRailLifecycle::Available,
        uses_funding_key: false,
        derivation_path: None,
        supports_send: true,
        supports_receive: true,
    },
    PaymentRailSpec {
        id: rail_ids::BTC_ONCHAIN,
        label: "On-Chain Bitcoin (BIP-84 / Taproot)",
        short_label: "Bitcoin On-Chain",
        description: "Self-custodial native SegWit & Taproot wallet derived from your Unified Funding Key.",
        category: PaymentRailCategory::FutureAssets,
        lifecycle: PaymentRailLifecycle::Planned,
        uses_funding_key: true,
        derivation_path: Some(derivation_paths::FUTURE_BTC_SEGWIT_ACCOUNT),
        supports_send: true,
        supports_receive: true,
    },
    PaymentRailSpec {
        id: rail_ids::EVM_STABLECOIN,
        label: "Stablecoins & EVM (USDC / USDT)",
        short_label: "Stablecoins (EVM)",
        description: "Dollar-pegged stablecoins derived deterministically from the same 12-word Funding Key.",
        category: PaymentRailCategory::FutureAssets,
        lifecycle: PaymentRailLifecycle::Planned,
        uses_funding_key: true,
        derivation_path: Some(derivation_paths::FUTURE_EVM_ACCOUNT),
        supports_send: true,
        supports_receive: true,
    },
    PaymentRailSpec {
        id: rail_ids::SOLANA_STABLECOIN,
        label: "Solana & SPL Stablecoins",
        short_label: "Solana / USDC",
        description: "Fast low-fee stablecoin & SPL settlement backed by your Unified Funding Key.",
        category: PaymentRailCategory::FutureAssets,
        lifecycle: PaymentRailLifecycle::Planned,
        uses_funding_key: true,
        derivation_path: Some(derivation_paths::FUTURE_SOLANA_ACCOUNT),
        supports_send: true,
        supports_receive: true,
    },
];

/// Look up a payment rail spec by its stable ID.
pub fn find_rail_spec(id: &str) -> Option<&'static PaymentRailSpec> {
    PAYMENT_RAIL_CATALOG.iter().find(|r| r.id == id)
}

/// Returns true if any rail ID in `enabled_rails` requires the Unified BIP-39 Funding Key.
pub fn any_rail_requires_funding_key(enabled_rails: &[String]) -> bool {
    enabled_rails
        .iter()
        .filter_map(|id| find_rail_spec(id))
        .any(|spec| spec.uses_funding_key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn test_catalog_ids_and_paths_unique() {
        let mut ids = HashSet::new();
        let mut paths = HashSet::new();
        for spec in PAYMENT_RAIL_CATALOG {
            assert!(ids.insert(spec.id), "duplicate rail id: {}", spec.id);
            if let Some(path) = spec.derivation_path {
                assert!(
                    paths.insert(path),
                    "overlapping derivation path: {} on {}",
                    path,
                    spec.id
                );
            }
        }
    }

    #[test]
    fn test_funding_key_requirement_detection() {
        assert!(!any_rail_requires_funding_key(&[
            rail_ids::NWC.to_string(),
            rail_ids::WEBLN.to_string(),
        ]));
        assert!(any_rail_requires_funding_key(&[
            rail_ids::NWC.to_string(),
            rail_ids::CASHU_DIRECT.to_string(),
        ]));
        assert!(any_rail_requires_funding_key(&[
            rail_ids::EVM_STABLECOIN.to_string(),
        ]));
    }
}
