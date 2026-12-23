//! Unified 24-Word Post-Quantum BIP-39 Funding Key derivation registry &
//! extensible multi-rail payment catalog.
//!
//! `nostr.blue` stores a single per-account BIP-39 phrase (`funds_mnemonic`) in
//! platform secure storage (`FUNDS_SCHEMA_V3 = 3`, defaulting to 24 words /
//! 256-bit entropy while remaining backward-compatible with imported 12-word
//! phrases). Every built-in self-custodial wallet derives from a non-overlapping
//! deterministic path so one recovery phrase covers Cashu, Mostro P2P, Scruple
//! On-Chain L1, and Scruple eCash without collisions.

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

    /// Scruple On-Chain L1 post-quantum SQIsign HD derivation (even = receive, odd = change).
    pub const SCRUPLE_ONCHAIN_SPEC: &str = "scruple-hd-v1 (SQIsign L1, even receive / odd change)";

    /// Scruple SIP-0002 eCash BLAKE3 HD derivation + SQIsign P2PK receiving key (account 2).
    pub const SCRUPLE_ECASH_SPEC: &str = "scruple-ecash-hd-v1 (SIP-0002, account 2 P2PK)";
}

/// Stable string IDs for payment rails persisted in `UserPrefsBlob`.
///
/// Stored as strings rather than a closed enum in preferences so newer rails
/// added on one device round-trip intact on older versions or feature-restricted
/// builds (e.g. Google Play).
pub mod rail_ids {
    pub const CASHU_DIRECT: &str = "cashu_direct";
    pub const CASHU_LIGHTNING: &str = "cashu_lightning";
    pub const SCRUPLE_ECASH: &str = "scruple_ecash";
    pub const SCRUPLE_ONCHAIN: &str = "scruple_onchain";
    pub const NWC: &str = "nwc";
    pub const WEBLN: &str = "webln";
    pub const EXTERNAL_QR: &str = "external_qr";
    pub const NIP_A3_PAYTO: &str = "nip_a3_payto";
    pub const PAY_LATER: &str = "pay_later";
}

/// Settlement asset family supported by a payment rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaymentAssetKind {
    /// Bitcoin / Lightning / Cashu settled in satoshis.
    BtcSats,
    /// Scruple (`XSL` / `℈`) settled in grains (`1 XSL = 100,000,000 grains`).
    ScrupleGrains,
    /// Target-driven rail supporting multiple assets (e.g. NIP-A3 `payto`).
    MultiAsset,
}

/// Category grouping for the `/settings/payments` portal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaymentRailCategory {
    BuiltInFundingKey,
    ExternalWallet,
    DirectAndInvoice,
}

/// Static catalog entry describing one active payment rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaymentRailSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub short_label: &'static str,
    pub description: &'static str,
    pub category: PaymentRailCategory,
    pub asset: PaymentAssetKind,
    /// True when enabling this rail derives keys from the Unified BIP-39 Funding Key.
    pub uses_funding_key: bool,
    pub derivation_path: Option<&'static str>,
    pub supports_send: bool,
    pub supports_receive: bool,
}

/// Complete catalog of implemented payment rails.
pub const PAYMENT_RAIL_CATALOG: &[PaymentRailSpec] = &[
    PaymentRailSpec {
        id: rail_ids::CASHU_DIRECT,
        label: "Cashu Ecash (Direct & P2PK)",
        short_label: "Cashu Direct",
        description: "Send instant, zero-routing-fee ecash tokens directly to merchants & nutzap recipients.",
        category: PaymentRailCategory::BuiltInFundingKey,
        asset: PaymentAssetKind::BtcSats,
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
        asset: PaymentAssetKind::BtcSats,
        uses_funding_key: true,
        derivation_path: Some(derivation_paths::CASHU_NUT13_SEED_SPEC),
        supports_send: true,
        supports_receive: false,
    },
    PaymentRailSpec {
        id: rail_ids::SCRUPLE_ECASH,
        label: "Scruple eCash (SIP-0002)",
        short_label: "Scruple eCash",
        description: "Send instant post-quantum SIP-0002 Scruple eCash tips and direct merchant payments.",
        category: PaymentRailCategory::BuiltInFundingKey,
        asset: PaymentAssetKind::ScrupleGrains,
        uses_funding_key: true,
        derivation_path: Some(derivation_paths::SCRUPLE_ECASH_SPEC),
        supports_send: true,
        supports_receive: true,
    },
    PaymentRailSpec {
        id: rail_ids::SCRUPLE_ONCHAIN,
        label: "Scruple On-Chain (L1)",
        short_label: "Scruple On-Chain",
        description: "Send and receive self-custodial post-quantum Scruple L1 UTXO transactions via Electrum.",
        category: PaymentRailCategory::BuiltInFundingKey,
        asset: PaymentAssetKind::ScrupleGrains,
        uses_funding_key: true,
        derivation_path: Some(derivation_paths::SCRUPLE_ONCHAIN_SPEC),
        supports_send: true,
        supports_receive: true,
    },
    PaymentRailSpec {
        id: rail_ids::NWC,
        label: "Nostr Wallet Connect (NIP-47)",
        short_label: "NWC Lightning",
        description: "Connect Alby, Coinos, Primal, Mutiny, Zeus, or your own node for one-click Lightning payments.",
        category: PaymentRailCategory::ExternalWallet,
        asset: PaymentAssetKind::BtcSats,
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
        asset: PaymentAssetKind::BtcSats,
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
        asset: PaymentAssetKind::BtcSats,
        uses_funding_key: false,
        derivation_path: None,
        supports_send: true,
        supports_receive: true,
    },
    PaymentRailSpec {
        id: rail_ids::NIP_A3_PAYTO,
        label: "Multi-Asset Payment Targets (NIP-A3)",
        short_label: "NIP-A3 PayTo",
        description: "Use merchants' published Lightning, Bitcoin, Scruple, BIP-353, and multi-currency payto targets.",
        category: PaymentRailCategory::DirectAndInvoice,
        asset: PaymentAssetKind::MultiAsset,
        uses_funding_key: false,
        derivation_path: None,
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
            rail_ids::SCRUPLE_ECASH.to_string(),
        ]));
        assert!(any_rail_requires_funding_key(&[
            rail_ids::SCRUPLE_ONCHAIN.to_string(),
        ]));
    }
}
