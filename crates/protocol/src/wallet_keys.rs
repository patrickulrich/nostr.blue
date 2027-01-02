//! Unified 24-Word Post-Quantum BIP-39 Funding Key derivation registry &
//! extensible multi-rail payment catalog.
//!
//! `nostr.blue` stores a single per-account BIP-39 phrase (`funds_mnemonic`) in
//! platform secure storage (`FUNDS_SCHEMA_V3 = 3`, defaulting to 24 words /
//! 256-bit entropy while remaining backward-compatible with imported 12-word
//! phrases). Every built-in self-custodial wallet derives from a non-overlapping
//! deterministic path so one recovery phrase covers Cashu, Mostro P2P, Scruple
//! On-Chain L1, and Scruple eCash without collisions.

use bip39::Mnemonic;
use hmac::{Hmac, KeyInit, Mac};
use nostr::key::{Keys, SecretKey};
use secp256k1::{PublicKey as SecpPublicKey, Scalar, Secp256k1, SecretKey as SecpSecretKey};
use serde::{Deserialize, Serialize};
use sha2::Sha512;
use zeroize::Zeroizing;

type HmacSha512 = Hmac<Sha512>;

const BIP32_PURPOSE: u32 = 44;
const BIP32_NOSTR_COIN: u32 = 1237;
const HARDENED_BIT: u32 = 1 << 31;

/// Generate a fresh 24-word BIP-39 Funding Key mnemonic using 256 bits of OS entropy.
///
/// Default for the unified BIP-39 Funding Key (`FUNDS_SCHEMA_V3`), powering
/// Cashu, Mostro P2P, Spark, Bitcoin Cash L1, Scruple On-Chain L1, and Scruple eCash.
pub fn generate_funding_mnemonic_24() -> Result<String, String> {
    let mut entropy = Zeroizing::new([0u8; 32]);
    getrandom::getrandom(&mut *entropy).map_err(|e| format!("Entropy generation failed: {e}"))?;
    let mnemonic = Mnemonic::from_entropy(&*entropy).map_err(|e| e.to_string())?;
    Ok(mnemonic.to_string())
}

fn derive_child_priv(
    secp: &Secp256k1<secp256k1::SignOnly>,
    parent_key: &SecpSecretKey,
    parent_chain: &[u8; 32],
    child_num: u32,
) -> Result<(SecpSecretKey, Zeroizing<[u8; 32]>), String> {
    let mut mac =
        HmacSha512::new_from_slice(parent_chain).map_err(|e| format!("HMAC init failed: {e}"))?;
    if child_num & HARDENED_BIT != 0 {
        mac.update(&[0u8]);
        mac.update(&parent_key.secret_bytes());
    } else {
        let pubkey = SecpPublicKey::from_secret_key(secp, parent_key);
        mac.update(&pubkey.serialize());
    }
    mac.update(&child_num.to_be_bytes());
    let output: Zeroizing<[u8; 64]> = Zeroizing::new(mac.finalize().into_bytes().into());

    let il = SecpSecretKey::from_slice(&output[..32])
        .map_err(|e| format!("Invalid derived scalar: {e}"))?;
    let parent_scalar = Scalar::from_be_bytes(parent_key.secret_bytes())
        .map_err(|e| format!("Invalid parent scalar: {e}"))?;
    let child_key = il
        .add_tweak(&parent_scalar)
        .map_err(|e| format!("BIP-32 scalar tweak failed: {e}"))?;

    let mut child_chain = Zeroizing::new([0u8; 32]);
    child_chain.copy_from_slice(&output[32..]);
    Ok((child_key, child_chain))
}

fn derive_bip32_secp_node_from_seed(
    seed: &[u8; 64],
    path: &[u32],
) -> Result<(SecpSecretKey, Zeroizing<[u8; 32]>), String> {
    let mut master_mac =
        HmacSha512::new_from_slice(b"Bitcoin seed").map_err(|e| format!("HMAC init failed: {e}"))?;
    master_mac.update(seed);
    let master: Zeroizing<[u8; 64]> = Zeroizing::new(master_mac.finalize().into_bytes().into());

    let mut key = SecpSecretKey::from_slice(&master[..32])
        .map_err(|e| format!("Invalid BIP-32 master key: {e}"))?;
    let mut chain = Zeroizing::new([0u8; 32]);
    chain.copy_from_slice(&master[32..]);

    let secp = Secp256k1::signing_only();
    for &child_num in path {
        let (next_key, next_chain) = derive_child_priv(&secp, &key, &chain, child_num)?;
        key = next_key;
        chain = next_chain;
    }
    Ok((key, chain))
}

/// Cached 64-byte BIP-39 seed derived once via PBKDF2-HMAC-SHA512.
///
/// Automatically zeroized on drop and redacted from `Debug` output so callers
/// deriving multiple accounts, epochs, or child indices pay PBKDF2 once instead
/// of per-index.
#[derive(Clone)]
pub struct Bip39Seed {
    bytes: Zeroizing<[u8; 64]>,
}

impl std::fmt::Debug for Bip39Seed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Bip39Seed(<redacted>)")
    }
}

impl Bip39Seed {
    /// Parse a BIP-39 English mnemonic and derive its 64-byte seed once.
    pub fn from_mnemonic(mnemonic: &str, passphrase: Option<&str>) -> Result<Self, String> {
        let parsed = Mnemonic::parse_in_normalized(bip39::Language::English, mnemonic.trim())
            .map_err(|e| format!("Invalid BIP-39 mnemonic: {e}"))?;
        let bytes = Zeroizing::new(parsed.to_seed_normalized(passphrase.unwrap_or("")));
        Ok(Self { bytes })
    }

    /// Derive a cached BIP-32 branch key at `m/44'/1237'/{account}'/{type_index}`.
    pub fn derive_nostr_hd_branch(
        &self,
        account: u32,
        type_index: u32,
    ) -> Result<NostrHdBranchKey, String> {
        NostrHdBranchKey::from_seed(self, account, type_index)
    }

    /// Derive a single Nostr [`Keys`] at `m/44'/1237'/{account}'/{type_index}/{index}`.
    pub fn derive_nostr_hd_key(
        &self,
        account: u32,
        type_index: u32,
        index: u32,
    ) -> Result<Keys, String> {
        self.derive_nostr_hd_branch(account, type_index)?
            .derive_index(index)
    }
}

/// Cached BIP-32 extended private key at `m/44'/1237'/{account}'/{type_index}`.
///
/// Stores the zeroized parent scalar, chain code, and compressed parent pubkey
/// so deriving child indices `0..N` performs a single unhardened BIP-32 step
/// (one HMAC-SHA512 + scalar tweak) with zero PBKDF2-HMAC-SHA512 overhead.
#[derive(Clone)]
pub struct NostrHdBranchKey {
    key_bytes: Zeroizing<[u8; 32]>,
    chain_code: Zeroizing<[u8; 32]>,
    parent_pubkey: [u8; 33],
}

impl std::fmt::Debug for NostrHdBranchKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NostrHdBranchKey(<redacted>)")
    }
}

impl NostrHdBranchKey {
    /// Derive a cached branch key directly from a BIP-39 mnemonic + optional passphrase.
    pub fn from_mnemonic(
        mnemonic: &str,
        passphrase: Option<&str>,
        account: u32,
        type_index: u32,
    ) -> Result<Self, String> {
        let seed = Bip39Seed::from_mnemonic(mnemonic, passphrase)?;
        Self::from_seed(&seed, account, type_index)
    }

    /// Derive a cached branch key at `m/44'/1237'/{account}'/{type_index}` from a
    /// precomputed [`Bip39Seed`].
    pub fn from_seed(seed: &Bip39Seed, account: u32, type_index: u32) -> Result<Self, String> {
        if account & HARDENED_BIT != 0 || type_index & HARDENED_BIT != 0 {
            return Err("BIP-32 path component out of range (must be < 2^31)".to_string());
        }
        let path = [
            BIP32_PURPOSE | HARDENED_BIT,
            BIP32_NOSTR_COIN | HARDENED_BIT,
            account | HARDENED_BIT,
            type_index,
        ];
        let (key, chain_code) = derive_bip32_secp_node_from_seed(&seed.bytes, &path)?;
        let secp = Secp256k1::signing_only();
        let parent_pubkey = SecpPublicKey::from_secret_key(&secp, &key).serialize();
        let key_bytes = Zeroizing::new(key.secret_bytes());
        Ok(Self {
            key_bytes,
            chain_code,
            parent_pubkey,
        })
    }

    /// Derive the unhardened child [`Keys`] at `index` (`0..2^31`) under this branch.
    pub fn derive_index(&self, index: u32) -> Result<Keys, String> {
        if index & HARDENED_BIT != 0 {
            return Err("BIP-32 path component out of range (must be < 2^31)".to_string());
        }
        let mut mac = HmacSha512::new_from_slice(&*self.chain_code)
            .map_err(|e| format!("HMAC init failed: {e}"))?;
        mac.update(&self.parent_pubkey);
        mac.update(&index.to_be_bytes());
        let output: Zeroizing<[u8; 64]> = Zeroizing::new(mac.finalize().into_bytes().into());

        let il = SecpSecretKey::from_slice(&output[..32])
            .map_err(|e| format!("Invalid derived scalar: {e}"))?;
        let parent_scalar = Scalar::from_be_bytes(*self.key_bytes)
            .map_err(|e| format!("Invalid parent scalar: {e}"))?;
        let child_key = il
            .add_tweak(&parent_scalar)
            .map_err(|e| format!("BIP-32 scalar tweak failed: {e}"))?;

        let raw = Zeroizing::new(child_key.secret_bytes());
        let nostr_sk =
            SecretKey::from_slice(&*raw).map_err(|e| format!("Invalid Nostr secret key: {e}"))?;
        Ok(Keys::new(nostr_sk))
    }
}

pub(crate) fn derive_bip32_secp_privkey(
    mnemonic: &str,
    passphrase: Option<&str>,
    path: &[u32],
) -> Result<SecpSecretKey, String> {
    let seed = Bip39Seed::from_mnemonic(mnemonic, passphrase)?;
    let (key, _chain) = derive_bip32_secp_node_from_seed(&seed.bytes, path)?;
    Ok(key)
}

/// Derive a deterministic Nostr [`Keys`] from a BIP-39 wallet Funding Key at
/// BIP-32 path `m/44'/1237'/{account}'/{type_index}/{index}`.
///
/// Used exclusively for self-custodial wallet HD paths (Cashu P2PK `17375'` and
/// Mostro P2P `38383'`). Nostr social identities use CSPRNG [`Keys::generate`]
/// and NIP-49 `ncryptsec`, not mnemonic derivation.
pub fn derive_nostr_hd_key(
    mnemonic: &str,
    passphrase: Option<&str>,
    account: u32,
    type_index: u32,
    index: u32,
) -> Result<Keys, String> {
    let seed = Bip39Seed::from_mnemonic(mnemonic, passphrase)?;
    seed.derive_nostr_hd_key(account, type_index, index)
}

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

    /// Bitcoin L1 Funding Key Native SegWit v0 (BIP-84 P2WPKH, `bc1q…`, `0` = receive, `1` = change).
    /// Intentionally excludes Taproot/BIP-86 so unspent Funding Key pubkeys remain HASH160-hidden.
    pub const BTC_BIP84_PATH: &str = "m/84'/0'/0'/{0|1}/{index}";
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
    pub const BTC_ONCHAIN_FUNDING: &str = "btc_onchain_funding";
    pub const BTC_ONCHAIN_NIPBC: &str = "btc_onchain_nipbc";
    pub const SCRUPLE_ECASH: &str = "scruple_ecash";
    pub const SCRUPLE_ONCHAIN: &str = "scruple_onchain";
    pub const BCH_ONCHAIN: &str = "bch_onchain";
    pub const NWC: &str = "nwc";
    pub const CLINK_DEBIT: &str = "clink_debit";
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
        id: rail_ids::BTC_ONCHAIN_FUNDING,
        label: "Bitcoin On-Chain (Funding Key · SegWit)",
        short_label: "BTC On-Chain (SegWit)",
        description: "Self-custodial BIP-84 Native SegWit v0 (bc1q) Bitcoin L1 wallet rooted in your Funding Key; sends standard BTC, BIP-352 Silent Payments, and NIP-BC On-Chain Zaps.",
        category: PaymentRailCategory::BuiltInFundingKey,
        asset: PaymentAssetKind::BtcSats,
        uses_funding_key: true,
        derivation_path: Some(derivation_paths::BTC_BIP84_PATH),
        supports_send: true,
        supports_receive: true,
    },
    PaymentRailSpec {
        id: rail_ids::BTC_ONCHAIN_NIPBC,
        label: "Bitcoin On-Chain (NIP-BC · Nostr Key)",
        short_label: "BTC NIP-BC",
        description: "Deterministic BIP-341 Taproot (bc1p) wallet derived from your Nostr identity key for receiving NIP-BC On-Chain Zaps (kind:8333) and sweeping to SegWit.",
        category: PaymentRailCategory::ExternalWallet,
        asset: PaymentAssetKind::BtcSats,
        uses_funding_key: false,
        derivation_path: None,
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
        id: rail_ids::CLINK_DEBIT,
        label: "CLINK Debits (Nostr Key Authorized)",
        short_label: "CLINK Debit",
        description: "Connect a remote Lightning service via a CLINK ndebit pointer authorized by your Nostr key (spend-only, no shared secrets).",
        category: PaymentRailCategory::ExternalWallet,
        asset: PaymentAssetKind::BtcSats,
        uses_funding_key: false,
        derivation_path: None,
        supports_send: true,
        supports_receive: false,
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
        assert!(btc_ids.contains(rail_ids::CLINK_DEBIT));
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

    #[test]
    fn test_bip32_nostr_hd_matches_official_spec_vectors() {
        // Official NIP-06 spec test vector #1 (12 words, m/44'/1237'/0'/0/0)
        let k1 = derive_nostr_hd_key(
            "leader monkey parrot ring guide accident before fence cannon height naive bean",
            None,
            0,
            0,
            0,
        )
        .unwrap();
        assert_eq!(
            k1.secret_key().to_secret_hex(),
            "7f7ff03d123792d6ac594bfa67bf6d0c0ab55b6b1fdb6249303fe861f1ccba9a"
        );
        assert_eq!(
            k1.public_key().to_hex(),
            "17162c921dc4d2518f9a101db33695df1afb56ab82f5ff3e5da6eec3ca5cd917"
        );

        // Official NIP-06 spec test vector #2 (24 words, m/44'/1237'/0'/0/0)
        let k2 = derive_nostr_hd_key(
            "what bleak badge arrange retreat wolf trade produce cricket blur garlic valid proud rude strong choose busy staff weather area salt hollow arm fade",
            None,
            0,
            0,
            0,
        )
        .unwrap();
        assert_eq!(
            k2.secret_key().to_secret_hex(),
            "c15d739894c81a2fcfd3a2df85a0d2c0dbc47a280d092799f144d73d7ae78add"
        );
        assert_eq!(
            k2.public_key().to_hex(),
            "d41b22899549e1f3d335a31002cfd382174006e166d3e658e3a5eecdb6463573"
        );
    }

    #[test]
    fn test_wallet_hd_paths_distinct_and_passphrase_sensitive() {
        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let cashu_p2pk = derive_nostr_hd_key(words, None, 17375, 0, 0).unwrap();
        let mostro_id = derive_nostr_hd_key(words, None, 38383, 0, 0).unwrap();
        let mostro_t1 = derive_nostr_hd_key(words, None, 38383, 0, 1).unwrap();
        let mostro_pass = derive_nostr_hd_key(words, Some("secret"), 38383, 0, 0).unwrap();

        assert_ne!(cashu_p2pk.public_key(), mostro_id.public_key());
        assert_ne!(mostro_id.public_key(), mostro_t1.public_key());
        assert_ne!(mostro_id.public_key(), mostro_pass.public_key());
        assert_eq!(
            mostro_id.public_key(),
            derive_nostr_hd_key(words, None, 38383, 0, 0).unwrap().public_key()
        );
    }

    #[test]
    fn test_generate_funding_mnemonic_24_valid_and_derives() {
        let words = generate_funding_mnemonic_24().unwrap();
        assert_eq!(words.split_whitespace().count(), 24);
        let k0 = derive_nostr_hd_key(&words, None, 38383, 0, 0).unwrap();
        let k1 = derive_nostr_hd_key(&words, None, 38383, 0, 1).unwrap();
        assert_ne!(k0.public_key(), k1.public_key());
    }

    #[test]
    fn test_cached_branch_matches_mnemonic_derivation_across_epochs_and_indices() {
        let words =
            "leader monkey parrot ring guide accident before fence cannon height naive bean";
        for passphrase in [None, Some("passphrase")] {
            let seed = Bip39Seed::from_mnemonic(words, passphrase).unwrap();
            assert_eq!(format!("{seed:?}"), "Bip39Seed(<redacted>)");
            for epoch in [0u32, 1, 3] {
                let branch = seed.derive_nostr_hd_branch(38383, epoch).unwrap();
                assert_eq!(format!("{branch:?}"), "NostrHdBranchKey(<redacted>)");
                for idx in [0u32, 1, 2, 5, 42, 200] {
                    let direct = derive_nostr_hd_key(words, passphrase, 38383, epoch, idx).unwrap();
                    let cached = branch.derive_index(idx).unwrap();
                    assert_eq!(
                        cached.secret_key().to_secret_hex(),
                        direct.secret_key().to_secret_hex(),
                        "secret mismatch for epoch={epoch} idx={idx} passphrase={passphrase:?}"
                    );
                    assert_eq!(
                        cached.public_key().to_hex(),
                        direct.public_key().to_hex(),
                        "pubkey mismatch for epoch={epoch} idx={idx} passphrase={passphrase:?}"
                    );
                }
                assert!(
                    branch.derive_index(HARDENED_BIT).is_err(),
                    "hardened child index must be rejected"
                );
            }
        }
    }
}
