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

    /// Bitcoin Cash BIP-44 SLIP-44 coin 145 HD derivation (`0` = receive, `1` = change).
    pub const BCH_BIP44_PATH: &str = "m/44'/145'/0'/{0|1}/{index}";

    /// Spark Bitcoin L2 + Lightning BIP-32 HD derivation (`0'` Identity, `1'` Signing,
    /// `2'` Deposit, `3'` Static Deposit, `4'` HTLC Preimage; Mainnet account `1'`).
    pub const SPARK_BIP32_PATH: &str = "m/8797555'/1'/{0'|1'|2'|3'|4'}";
}

/// Stable string IDs for payment rails persisted in `UserPrefsBlob`.
///
/// Stored as strings rather than a closed enum in preferences so newer rails
/// added on one device round-trip intact on older versions or feature-restricted
/// builds (e.g. Google Play).
pub mod rail_ids {
    pub const CASHU_DIRECT: &str = "cashu_direct";
    pub const CASHU_LIGHTNING: &str = "cashu_lightning";
    pub const SPARK: &str = "spark";
    pub const SCRUPLE_ECASH: &str = "scruple_ecash";
    pub const SCRUPLE_ONCHAIN: &str = "scruple_onchain";
    pub const BCH_ONCHAIN: &str = "bch_onchain";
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
    /// Bitcoin Cash (`BCH`) settled in satoshis (`1 BCH = 100,000,000 sats`).
    BchSats,
    /// Target-driven rail supporting multiple assets (e.g. NIP-A3 `payto`).
    MultiAsset,
}

/// Static metadata describing a top-level settlement currency / asset exposed in
/// the Asset-First payment UI (`/welcome`, `/settings/payments`, `ZapModal`, `WalletRailPicker`).
///
/// Adding a new provider for an existing asset (e.g., a future Bitcoin wallet
/// provider under [`PaymentAssetKind::BtcSats`]) only requires adding its
/// [`PaymentRailSpec`] entry to [`PAYMENT_RAIL_CATALOG`] with
/// `asset: PaymentAssetKind::BtcSats`; it automatically inherits asset grouping,
/// per-asset priority ordering, and Funding Key detection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaymentAssetSpec {
    pub kind: PaymentAssetKind,
    pub id: &'static str,
    pub name: &'static str,
    pub ticker: &'static str,
    pub unit_label: &'static str,
    pub description: &'static str,
    pub default_enabled: bool,
}

/// Top-level settlement currencies in the Asset-First payment catalog.
pub const PAYMENT_ASSET_CATALOG: &[PaymentAssetSpec] = &[
    PaymentAssetSpec {
        kind: PaymentAssetKind::BtcSats,
        id: "bitcoin",
        name: "Bitcoin",
        ticker: "BTC",
        unit_label: "sats",
        description: "Send zaps, pay Lightning invoices, and shop on Marketplace using your preferred Bitcoin providers.",
        default_enabled: true,
    },
    PaymentAssetSpec {
        kind: PaymentAssetKind::ScrupleGrains,
        id: "scruple",
        name: "Scruple",
        ticker: "XSL",
        unit_label: "℈ / grains",
        description: "Opt-in post-quantum currency with instant SIP-0002 private eCash and self-custodial SQIsign L1.",
        default_enabled: false,
    },
    PaymentAssetSpec {
        kind: PaymentAssetKind::BchSats,
        id: "bitcoincash",
        name: "Bitcoin Cash",
        ticker: "BCH",
        unit_label: "BCH / sats",
        description: "Opt-in self-custodial Bitcoin Cash (BCH) L1 wallet for sub-cent Nostr tips and peer-to-peer commerce.",
        default_enabled: false,
    },
];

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
        id: rail_ids::SPARK,
        label: "Spark Lightning (Self-Custodial)",
        short_label: "Spark Lightning",
        description: "Send and receive instant self-custodial Bitcoin Lightning, hosted Lightning Addresses, and zero-fee Spark transfers.",
        category: PaymentRailCategory::BuiltInFundingKey,
        asset: PaymentAssetKind::BtcSats,
        uses_funding_key: true,
        derivation_path: Some(derivation_paths::SPARK_BIP32_PATH),
        supports_send: true,
        supports_receive: true,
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
        id: rail_ids::BCH_ONCHAIN,
        label: "Bitcoin Cash (On-Chain)",
        short_label: "Bitcoin Cash",
        description: "Send and receive self-custodial Bitcoin Cash (BCH) tips and payments via Fulcrum Electrum.",
        category: PaymentRailCategory::BuiltInFundingKey,
        asset: PaymentAssetKind::BchSats,
        uses_funding_key: true,
        derivation_path: Some(derivation_paths::BCH_BIP44_PATH),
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

/// Look up the top-level asset spec for a [`PaymentAssetKind`].
pub fn find_asset_spec(kind: PaymentAssetKind) -> Option<&'static PaymentAssetSpec> {
    PAYMENT_ASSET_CATALOG.iter().find(|a| a.kind == kind)
}

/// Iterate over every implemented payment rail belonging to `asset`.
pub fn rails_for_asset(asset: PaymentAssetKind) -> impl Iterator<Item = &'static PaymentRailSpec> {
    PAYMENT_RAIL_CATALOG
        .iter()
        .filter(move |spec| spec.asset == asset)
}

/// Resolve the settlement asset family for a payment rail ID.
pub fn asset_for_rail(id: &str) -> Option<PaymentAssetKind> {
    find_rail_spec(id).map(|spec| spec.asset)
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
        assert!(any_rail_requires_funding_key(&[
            rail_ids::BCH_ONCHAIN.to_string(),
        ]));
        assert!(any_rail_requires_funding_key(&[
            rail_ids::SPARK.to_string(),
        ]));
    }

    #[test]
    fn test_asset_catalog_partitions_rails_without_overlap() {
        let btc_ids: HashSet<&str> = rails_for_asset(PaymentAssetKind::BtcSats)
            .map(|r| r.id)
            .collect();
        let scruple_ids: HashSet<&str> = rails_for_asset(PaymentAssetKind::ScrupleGrains)
            .map(|r| r.id)
            .collect();
        let bch_ids: HashSet<&str> = rails_for_asset(PaymentAssetKind::BchSats)
            .map(|r| r.id)
            .collect();
        let multi_ids: HashSet<&str> = rails_for_asset(PaymentAssetKind::MultiAsset)
            .map(|r| r.id)
            .collect();

        assert!(btc_ids.is_disjoint(&scruple_ids));
        assert!(btc_ids.is_disjoint(&bch_ids));
        assert!(btc_ids.is_disjoint(&multi_ids));
        assert!(scruple_ids.is_disjoint(&bch_ids));
        assert!(scruple_ids.is_disjoint(&multi_ids));
        assert!(bch_ids.is_disjoint(&multi_ids));

        assert!(btc_ids.contains(rail_ids::CASHU_DIRECT));
        assert!(btc_ids.contains(rail_ids::CASHU_LIGHTNING));
        assert!(btc_ids.contains(rail_ids::SPARK));
        assert!(btc_ids.contains(rail_ids::NWC));
        assert!(btc_ids.contains(rail_ids::WEBLN));
        assert!(btc_ids.contains(rail_ids::EXTERNAL_QR));

        assert!(scruple_ids.contains(rail_ids::SCRUPLE_ECASH));
        assert!(scruple_ids.contains(rail_ids::SCRUPLE_ONCHAIN));
        assert!(bch_ids.contains(rail_ids::BCH_ONCHAIN));
        assert!(multi_ids.contains(rail_ids::NIP_A3_PAYTO));

        for spec in PAYMENT_RAIL_CATALOG {
            assert_eq!(asset_for_rail(spec.id), Some(spec.asset));
            if spec.asset != PaymentAssetKind::MultiAsset {
                assert!(
                    find_asset_spec(spec.asset).is_some(),
                    "missing PAYMENT_ASSET_CATALOG entry for {:?}",
                    spec.asset
                );
            }
        }
        assert_eq!(asset_for_rail("nonexistent_rail"), None);
    }
}
