//! Native `xsl2:` M-of-N SQIsign Round-3 Level 1 Multisig Vaults (`P2-4`),
//! zero-secret `.scruple-vault.json` watch-only backups, and offline `PartialTx`
//! cosigning (propose, inspect, sign, merge, finalize).
//!
//! Ported from MIT-licensed `scruple` (`src/wallet.rs` & `src/multisig_qr.rs`).
//! Security invariants preserved verbatim:
//! - `1 <= threshold <= N <= 15` (`MAX_MULTISIG_KEYS`), strictly ascending unique 83-byte pubkeys.
//! - Curve-validated SQIsign public keys on vault construction and backup import.
//! - `scruple-vault-config-v1` format + `scruple-vault-backup-v1` BLAKE3 integrity checksum +
//!   `XXXX-XXXX` Vault Security Code matching `scruple` & `scruple-android` byte-for-byte.
//! - `MAX_PARTIAL_TX_FILE_BYTES = 4 MiB`, `MAX_PARTIAL_TX_SIGNATURES = 512`.
//! - `PartialTx::inspect` classifies `[vault change]` STRICTLY from caller-supplied trusted local
//!   vault hashes — NEVER from untrusted `PartialTx.multisig_descriptors`!

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use scruple_cash_core::{
    address_hash_from_pubkey, format_address_bech32m, is_supported_addr_version,
    multisig_address_hash, validate_public_key_curve, verify_signature, Encoder, Hash32, Network,
    ADDR_VERSION_MULTISIG_SQISIGN_L1, ADDR_VERSION_SQISIGN_L1, MAX_MULTISIG_KEYS, PK_LEN, SIG_LEN,
};
use serde::{Deserialize, Serialize};

use crate::error::{ScrupleError, ScrupleResult};
use crate::onchain::coin_selection::MAX_STANDARD_TX_OUTPUTS;
use crate::onchain::fees::is_high_fee;
use crate::onchain::hd::{derive_l1_keypair, derive_multisig_keypair, derive_multisig_pubkey};
use crate::onchain::tx::{
    sign_message_checked, OutPoint, Output, Transaction, TxAuth, Utxo, MAX_TX_IO, MAX_TX_SIZE,
    MIN_TX_AUTH_BYTES,
};
use crate::{L1_DUST_FLOOR_GRAINS, MIN_RELAY_FEE_PER_BYTE};

/// Format identifier for exportable zero-secret `.scruple-vault.json` public vault backups.
pub const VAULT_BACKUP_FORMAT_V1: &str = "scruple-vault-config-v1";
/// Maximum accepted address pool size per cosigner (guards against OOM/DoS).
pub const MAX_VAULT_POOL_SIZE: u32 = 20_000;
/// Maximum aggregate SQIsign public keys across all cosigners (active pool + backup reserve).
pub const MAX_VAULT_TOTAL_PUBKEYS: usize = 36_000;
/// Maximum accepted byte size of a `.scruple-vault.json` backup file (8 MiB).
pub const MAX_VAULT_BACKUP_FILE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum accepted byte size of a `PartialTx` JSON file (4 MiB).
pub const MAX_PARTIAL_TX_FILE_BYTES: usize = 4 * 1024 * 1024;
/// Hard upper bound on candidate signatures permitted inside a single `PartialTx`.
pub const MAX_PARTIAL_TX_SIGNATURES: usize = 512;
/// Maximum UTF-8 byte length of a vault or cosigner label.
pub const MAX_LABEL_BYTES: usize = 32;

/// Role of a cosigner key inside a multisig vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CosignerRole {
    Desktop,
    Phone,
    OfflineBackup,
    Other,
}

impl CosignerRole {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop PC",
            Self::Phone => "Phone",
            Self::OfflineBackup => "Paper Backup",
            Self::Other => "Cosigner",
        }
    }
}

/// Encode `Network` to its canonical multisig wire byte.
pub fn network_to_wire(network: Network) -> u8 {
    match network {
        Network::Mainnet => 0,
        Network::Testnet => 1,
        Network::Devnet => 2,
    }
}

fn network_config_name(network: Network) -> &'static str {
    match network {
        Network::Mainnet => "mainnet",
        Network::Testnet => "testnet",
        Network::Devnet => "devnet",
    }
}

fn parse_network_config_name(s: &str) -> ScrupleResult<Network> {
    match s.trim().to_ascii_lowercase().as_str() {
        "mainnet" => Ok(Network::Mainnet),
        "testnet" => Ok(Network::Testnet),
        "devnet" => Ok(Network::Devnet),
        other => Err(ScrupleError::InvalidArgument(format!(
            "unknown vault config network {other:?}"
        ))),
    }
}

/// Sanitize a user-typed label (strips ASCII control chars, truncates to `<= 32` UTF-8 bytes).
pub fn sanitize_label(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if (ch as u32) < 0x20 || ch == '\u{7f}' {
            continue;
        }
        if out.len() + ch.len_utf8() > MAX_LABEL_BYTES {
            break;
        }
        out.push(ch);
    }
    out
}

/// Compute the 8-digit human-verifiable Vault Security Code (`XXXX-XXXX`) from canonical
/// `(network, threshold, total_keys, addr_hash)`.
pub fn vault_security_code(
    network: Network,
    threshold: u8,
    total_keys: u8,
    addr_hash: &Hash32,
) -> String {
    crate::onchain::multisig_qr::proto_vault_security_code(
        crate::onchain::multisig_qr::proto_network_from_core(network),
        threshold,
        total_keys,
        addr_hash,
    )
}

/// Pack a slice of 83-byte SQIsign public keys into unpadded RFC 4648 §5 base64url.
pub fn pack_pubkey_pool_b64(pubkeys: &[[u8; PK_LEN]]) -> String {
    let mut raw = Vec::with_capacity(pubkeys.len() * PK_LEN);
    for pk in pubkeys {
        raw.extend_from_slice(pk);
    }
    URL_SAFE_NO_PAD.encode(&raw)
}

/// Unpack an unpadded RFC 4648 §5 base64url array of 83-byte SQIsign public keys.
pub fn unpack_pubkey_pool_b64(b64: &str) -> ScrupleResult<Vec<[u8; PK_LEN]>> {
    let trimmed = b64.trim();
    let max_raw_bytes = (MAX_VAULT_POOL_SIZE as usize) * PK_LEN;
    let max_b64_len = max_raw_bytes.div_ceil(3) * 4;
    if trimmed.len() > max_b64_len {
        return Err(ScrupleError::InvalidArgument(format!(
            "pubkey pool base64url length {} exceeds max {max_b64_len}",
            trimmed.len()
        )));
    }
    let raw = URL_SAFE_NO_PAD
        .decode(trimmed)
        .map_err(|e| ScrupleError::InvalidArgument(format!("invalid pubkey pool base64url: {e}")))?;
    if !raw.len().is_multiple_of(PK_LEN) {
        return Err(ScrupleError::InvalidArgument(format!(
            "pubkey pool byte length {} is not a multiple of {PK_LEN}",
            raw.len()
        )));
    }
    let count = raw.len() / PK_LEN;
    if count > MAX_VAULT_POOL_SIZE as usize {
        return Err(ScrupleError::InvalidArgument(format!(
            "pubkey pool count {count} exceeds max {MAX_VAULT_POOL_SIZE}"
        )));
    }
    let mut out = Vec::with_capacity(count);
    for &pk in raw.as_chunks::<PK_LEN>().0 {
        out.push(pk);
    }
    Ok(out)
}

/// Canonical M-of-N SQIsign Round-3 Level 1 multisig descriptor.
///
/// Public keys are always sorted strictly ascending so every cosigner derives the exact
/// same `xsl1z...` Bech32m address regardless of argument order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultisigDescriptor {
    pub threshold: u8,
    pub pubkeys: Vec<[u8; PK_LEN]>,
}

#[derive(Serialize, Deserialize)]
struct MultisigDescriptorSerde {
    threshold: u8,
    pubkeys: Vec<String>,
}

impl Serialize for MultisigDescriptor {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let proxy = MultisigDescriptorSerde {
            threshold: self.threshold,
            pubkeys: self.pubkeys.iter().map(hex::encode).collect(),
        };
        proxy.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for MultisigDescriptor {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let proxy = MultisigDescriptorSerde::deserialize(deserializer)?;
        let mut pubkeys = Vec::with_capacity(proxy.pubkeys.len());
        for hex_pk in proxy.pubkeys {
            let raw = hex::decode(&hex_pk).map_err(serde::de::Error::custom)?;
            let pk: [u8; PK_LEN] = raw.try_into().map_err(|_| {
                serde::de::Error::custom(format!("multisig pubkey must be {PK_LEN} bytes"))
            })?;
            pubkeys.push(pk);
        }
        Ok(Self {
            threshold: proxy.threshold,
            pubkeys,
        })
    }
}

impl MultisigDescriptor {
    /// Create a canonical `MultisigDescriptor`, sorting `pubkeys` ascending and rejecting
    /// duplicate keys, `threshold == 0`, `threshold > N`, or `N > MAX_MULTISIG_KEYS`.
    pub fn new(threshold: u8, mut pubkeys: Vec<[u8; PK_LEN]>) -> ScrupleResult<Self> {
        pubkeys.sort();
        let desc = Self { threshold, pubkeys };
        desc.validate()?;
        Ok(desc)
    }

    /// Parse `threshold` and hex-encoded 83-byte public keys into a canonical `MultisigDescriptor`.
    pub fn from_hex(threshold: u8, pubkey_hexes: &[String]) -> ScrupleResult<Self> {
        let mut pubkeys = Vec::with_capacity(pubkey_hexes.len());
        for h in pubkey_hexes {
            let raw = hex::decode(h.trim())
                .map_err(|e| ScrupleError::InvalidArgument(format!("invalid pubkey hex: {e}")))?;
            let pk: [u8; PK_LEN] = raw.try_into().map_err(|v: Vec<u8>| {
                ScrupleError::InvalidArgument(format!(
                    "pubkey must be exactly {PK_LEN} bytes ({} hex chars), got {} bytes",
                    PK_LEN * 2,
                    v.len()
                ))
            })?;
            pubkeys.push(pk);
        }
        Self::new(threshold, pubkeys)
    }

    /// Validate that `threshold` and `pubkeys` satisfy all v2 multisig consensus invariants.
    pub fn validate(&self) -> ScrupleResult<()> {
        let _ = self.addr_hash()?;
        Ok(())
    }

    /// Derive the 32-byte `scruple-addr-v2` commitment hash.
    pub fn addr_hash(&self) -> ScrupleResult<Hash32> {
        multisig_address_hash(self.threshold, &self.pubkeys)
            .map_err(|e| ScrupleError::InvalidArgument(e.to_string()))
    }

    /// Format the canonical BIP-350 Bech32m `xsl1z...` address for `network`.
    pub fn address_bech32m(&self, network: Network) -> ScrupleResult<String> {
        let hash = self.addr_hash()?;
        Ok(format_address_bech32m(
            network,
            ADDR_VERSION_MULTISIG_SQISIGN_L1,
            &hash,
        ))
    }

    /// Exact wire length (bytes) of a finalized `TxAuth::Multisig` entry for this descriptor.
    pub fn auth_encoded_len(&self) -> usize {
        1 + 1 + 1 + self.pubkeys.len() * PK_LEN + 1 + (self.threshold as usize) * (1 + SIG_LEN)
    }
}

fn default_vault_change_index() -> u32 {
    1
}

/// Persisted cosigner entry inside a saved [`MultisigVault`] (public metadata only; zero secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultisigCosigner {
    pub label: String,
    pub role: CosignerRole,
    pub pubkey_hex: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pubkey_pool_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_reserve_b64: Option<String>,
}

impl MultisigCosigner {
    pub fn pubkey_bytes(&self) -> ScrupleResult<[u8; PK_LEN]> {
        let raw = hex::decode(self.pubkey_hex.trim()).map_err(|e| {
            ScrupleError::InvalidArgument(format!("invalid cosigner pubkey hex: {e}"))
        })?;
        raw.try_into().map_err(|v: Vec<u8>| {
            ScrupleError::InvalidArgument(format!(
                "cosigner pubkey must be {PK_LEN} bytes, got {} bytes",
                v.len()
            ))
        })
    }

    pub fn decode_pubkey_pool(&self) -> ScrupleResult<Vec<[u8; PK_LEN]>> {
        let pk0 = self.pubkey_bytes()?;
        match &self.pubkey_pool_b64 {
            None => Ok(vec![pk0]),
            Some(b64) if b64.trim().is_empty() => Ok(vec![pk0]),
            Some(b64) => {
                let pool = unpack_pubkey_pool_b64(b64)?;
                if pool.is_empty() {
                    return Err(ScrupleError::InvalidArgument(
                        "cosigner pubkey_pool_b64 is empty".into(),
                    ));
                }
                if pool[0] != pk0 {
                    return Err(ScrupleError::InvalidArgument(
                        "cosigner pubkey_pool_b64[0] does not match pubkey_hex".into(),
                    ));
                }
                Ok(pool)
            }
        }
    }

    pub fn decode_backup_reserve(&self) -> ScrupleResult<Vec<[u8; PK_LEN]>> {
        match &self.backup_reserve_b64 {
            None => Ok(Vec::new()),
            Some(b64) if b64.trim().is_empty() => Ok(Vec::new()),
            Some(b64) => unpack_pubkey_pool_b64(b64),
        }
    }

    pub fn pool_size(&self) -> u32 {
        self.decode_pubkey_pool()
            .map(|p| p.len() as u32)
            .unwrap_or(1)
    }

    pub fn pubkey_at(&self, index: u32) -> ScrupleResult<[u8; PK_LEN]> {
        if index == 0 {
            return self.pubkey_bytes();
        }
        let pool = self.decode_pubkey_pool()?;
        pool.get(index as usize).copied().ok_or_else(|| {
            ScrupleError::InvalidArgument(format!(
                "cosigner {:?} keypool index {index} out of bounds (pool size {})",
                self.label,
                pool.len()
            ))
        })
    }
}

/// Persisted M-of-N multisig vault (public descriptors only; zero secrets).
/// Wire-compatible with `scruple` & `scruple-android` `.scruple-vault.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultisigVault {
    pub id: String,
    pub name: String,
    pub threshold: u8,
    pub cosigners: Vec<MultisigCosigner>,
    pub created_at: u64,
    #[serde(default)]
    pub account: u32,
    #[serde(default)]
    pub next_receive_index: u32,
    #[serde(default = "default_vault_change_index")]
    pub next_change_index: u32,
}

impl MultisigVault {
    /// Construct and validate a canonical single-address `MultisigVault`.
    pub fn new(
        name: String,
        threshold: u8,
        cosigners: Vec<(String, CosignerRole, [u8; PK_LEN])>,
        created_at: u64,
    ) -> ScrupleResult<Self> {
        let pooled = cosigners
            .into_iter()
            .map(|(label, role, pk)| (label, role, vec![pk], None))
            .collect();
        Self::new_with_pools(name, threshold, 0, pooled, created_at)
    }

    /// Construct and validate a canonical rotating-address `MultisigVault` from per-cosigner
    /// public keypools (`0..pool_size`) and optional Paper Backup public reserves.
    #[allow(clippy::type_complexity)]
    pub fn new_with_pools(
        name: String,
        threshold: u8,
        account: u32,
        cosigners: Vec<(
            String,
            CosignerRole,
            Vec<[u8; PK_LEN]>,
            Option<Vec<[u8; PK_LEN]>>,
        )>,
        created_at: u64,
    ) -> ScrupleResult<Self> {
        if cosigners.is_empty() || cosigners.len() > MAX_MULTISIG_KEYS {
            return Err(ScrupleError::InvalidArgument(format!(
                "cosigner count {} out of range 1..={MAX_MULTISIG_KEYS}",
                cosigners.len()
            )));
        }
        if threshold == 0 || (threshold as usize) > cosigners.len() {
            return Err(ScrupleError::InvalidArgument(format!(
                "multisig threshold {threshold} out of range 1..={}",
                cosigners.len()
            )));
        }
        let expected_pool_len = cosigners[0].2.len();
        if expected_pool_len == 0 || expected_pool_len > MAX_VAULT_POOL_SIZE as usize {
            return Err(ScrupleError::InvalidArgument(format!(
                "vault pool size {expected_pool_len} out of range 1..={MAX_VAULT_POOL_SIZE}"
            )));
        }
        let mut total_pubkeys: usize = 0;
        for (_, _, pool, reserve) in &cosigners {
            if pool.len() != expected_pool_len {
                return Err(ScrupleError::InvalidArgument(format!(
                    "mismatched cosigner pool lengths ({} vs {expected_pool_len})",
                    pool.len()
                )));
            }
            let res_len = reserve.as_ref().map(|r| r.len()).unwrap_or(0);
            if expected_pool_len.saturating_add(res_len) > MAX_VAULT_POOL_SIZE as usize {
                return Err(ScrupleError::InvalidArgument(
                    "vault pool + backup reserve exceeds MAX_VAULT_POOL_SIZE".into(),
                ));
            }
            total_pubkeys = total_pubkeys
                .saturating_add(pool.len())
                .saturating_add(res_len);
            if total_pubkeys > MAX_VAULT_TOTAL_PUBKEYS {
                return Err(ScrupleError::InvalidArgument(format!(
                    "vault total public keys {total_pubkeys} exceeds max {MAX_VAULT_TOTAL_PUBKEYS}"
                )));
            }
        }
        let mut entries = cosigners;
        entries.sort_by_key(|(_, _, pool, _)| pool[0]);
        let pubkeys_0: Vec<[u8; PK_LEN]> = entries.iter().map(|(_, _, pool, _)| pool[0]).collect();
        let addr_hash = multisig_address_hash(threshold, &pubkeys_0)
            .map_err(|e| ScrupleError::InvalidArgument(e.to_string()))?;
        for idx in 1..expected_pool_len {
            for (i, (_, _, pool_i, _)) in entries.iter().enumerate() {
                let pk_i = pool_i[idx];
                for (_, _, pool_j, _) in &entries[(i + 1)..] {
                    if pk_i == pool_j[idx] {
                        return Err(ScrupleError::InvalidArgument(format!(
                            "duplicate cosigner public key at rotated pool index {idx}"
                        )));
                    }
                }
            }
        }
        let mut out_cosigners = Vec::with_capacity(entries.len());
        for (label, role, pool, reserve) in entries {
            for pk in &pool {
                validate_public_key_curve(pk)
                    .map_err(|e| ScrupleError::Crypto(format!("invalid SQIsign pubkey: {e}")))?;
            }
            if let Some(res) = &reserve {
                for pk in res {
                    validate_public_key_curve(pk).map_err(|e| {
                        ScrupleError::Crypto(format!("invalid reserve SQIsign pubkey: {e}"))
                    })?;
                }
            }
            let clean_label = {
                let s = sanitize_label(&label);
                if s.is_empty() {
                    role.display_name().to_string()
                } else {
                    s
                }
            };
            let pubkey_pool_b64 = if pool.len() > 1 {
                Some(pack_pubkey_pool_b64(&pool))
            } else {
                None
            };
            let backup_reserve_b64 = reserve.and_then(|res| {
                if res.is_empty() {
                    None
                } else {
                    Some(pack_pubkey_pool_b64(&res))
                }
            });
            out_cosigners.push(MultisigCosigner {
                label: clean_label,
                role,
                pubkey_hex: hex::encode(pool[0]),
                pubkey_pool_b64,
                backup_reserve_b64,
            });
        }
        let clean_name = {
            let s = sanitize_label(&name);
            if s.is_empty() {
                format!("{threshold}-of-{} Vault", out_cosigners.len())
            } else {
                s
            }
        };
        let vault = Self {
            id: hex::encode(addr_hash),
            name: clean_name,
            threshold,
            cosigners: out_cosigners,
            created_at,
            account,
            next_receive_index: 0,
            next_change_index: 1,
        };
        vault.validate()?;
        Ok(vault)
    }

    /// Validate structural invariants, canonical pubkey sort order, pool consistency, and `id` hash.
    pub fn validate(&self) -> ScrupleResult<()> {
        if self.cosigners.is_empty() || self.cosigners.len() > MAX_MULTISIG_KEYS {
            return Err(ScrupleError::InvalidArgument(format!(
                "cosigner count {} out of range 1..={MAX_MULTISIG_KEYS}",
                self.cosigners.len()
            )));
        }
        if self.threshold == 0 || (self.threshold as usize) > self.cosigners.len() {
            return Err(ScrupleError::InvalidArgument(format!(
                "multisig threshold {} out of range 1..={}",
                self.threshold,
                self.cosigners.len()
            )));
        }
        let mut pubkeys = Vec::with_capacity(self.cosigners.len());
        let mut pools: Vec<Vec<[u8; PK_LEN]>> = Vec::with_capacity(self.cosigners.len());
        let mut expected_pool_len: Option<usize> = None;
        let mut total_pubkeys: usize = 0;
        for c in &self.cosigners {
            let pool = c.decode_pubkey_pool()?;
            let res = c.decode_backup_reserve()?;
            if pool.len().saturating_add(res.len()) > MAX_VAULT_POOL_SIZE as usize {
                return Err(ScrupleError::InvalidArgument(
                    "cosigner pool + backup_reserve exceeds MAX_VAULT_POOL_SIZE".into(),
                ));
            }
            total_pubkeys = total_pubkeys
                .saturating_add(pool.len())
                .saturating_add(res.len());
            if total_pubkeys > MAX_VAULT_TOTAL_PUBKEYS {
                return Err(ScrupleError::InvalidArgument(format!(
                    "vault total public keys {total_pubkeys} exceeds max {MAX_VAULT_TOTAL_PUBKEYS}"
                )));
            }
            if let Some(exp) = expected_pool_len {
                if pool.len() != exp {
                    return Err(ScrupleError::InvalidArgument(format!(
                        "mismatched cosigner pool sizes ({} vs {exp})",
                        pool.len()
                    )));
                }
            } else {
                expected_pool_len = Some(pool.len());
            }
            pubkeys.push(pool[0]);
            pools.push(pool);
        }
        let hash = multisig_address_hash(self.threshold, &pubkeys)
            .map_err(|e| ScrupleError::InvalidArgument(e.to_string()))?;
        let expected_id = hex::encode(hash);
        if self.id != expected_id {
            return Err(ScrupleError::InvalidArgument(format!(
                "multisig vault id {:?} does not match derived hash {:?}",
                self.id, expected_id
            )));
        }
        let pool_len = expected_pool_len.unwrap_or(1);
        for idx in 1..pool_len {
            for (i, pool_i) in pools.iter().enumerate() {
                let pk_i = pool_i[idx];
                for pool_j in &pools[(i + 1)..] {
                    if pk_i == pool_j[idx] {
                        return Err(ScrupleError::InvalidArgument(format!(
                            "duplicate cosigner public key at rotated pool index {idx}"
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn pool_size(&self) -> u32 {
        self.cosigners.first().map(|c| c.pool_size()).unwrap_or(1)
    }

    pub fn is_rotating(&self) -> bool {
        self.pool_size() > 1
    }

    pub fn descriptor(&self) -> ScrupleResult<MultisigDescriptor> {
        self.descriptor_at(0)
    }

    pub fn descriptor_at(&self, index: u32) -> ScrupleResult<MultisigDescriptor> {
        let mut pubkeys = Vec::with_capacity(self.cosigners.len());
        for c in &self.cosigners {
            pubkeys.push(c.pubkey_at(index)?);
        }
        MultisigDescriptor::new(self.threshold, pubkeys)
    }

    pub fn addr_hash(&self) -> ScrupleResult<Hash32> {
        self.addr_hash_at(0)
    }

    pub fn addr_hash_at(&self, index: u32) -> ScrupleResult<Hash32> {
        self.descriptor_at(index)?.addr_hash()
    }

    pub fn address_bech32m(&self, network: Network) -> ScrupleResult<String> {
        self.address_bech32m_at(network, 0)
    }

    pub fn address_bech32m_at(&self, network: Network, index: u32) -> ScrupleResult<String> {
        let hash = self.addr_hash_at(index)?;
        Ok(format_address_bech32m(
            network,
            ADDR_VERSION_MULTISIG_SQISIGN_L1,
            &hash,
        ))
    }

    pub fn security_code(&self, network: Network) -> ScrupleResult<String> {
        let hash = self.addr_hash()?;
        Ok(vault_security_code(
            network,
            self.threshold,
            self.cosigners.len() as u8,
            &hash,
        ))
    }

    /// Maximum valid even receive index within this vault's active pool (`0` for non-rotating).
    pub fn max_receive_index(&self) -> u32 {
        let pool = self.pool_size();
        if pool <= 1 {
            0
        } else {
            (pool - 1) & !1
        }
    }

    /// Maximum valid odd change index within this vault's active pool (`0` for non-rotating).
    pub fn max_change_index(&self) -> u32 {
        let pool = self.pool_size();
        if pool <= 1 {
            0
        } else if !(pool - 1).is_multiple_of(2) {
            pool - 1
        } else {
            pool - 2
        }
    }

    /// Active receive index (`0` for single-address vaults, else clamped even pool index).
    pub fn current_receive_index(&self) -> u32 {
        if !self.is_rotating() {
            0
        } else {
            (self.next_receive_index & !1).min(self.max_receive_index())
        }
    }

    /// Active change index (`0` for single-address vaults, else clamped odd pool index).
    pub fn current_change_index(&self) -> u32 {
        if !self.is_rotating() {
            0
        } else {
            let odd = if !self.next_change_index.is_multiple_of(2) {
                self.next_change_index
            } else {
                self.next_change_index.saturating_add(1)
            };
            odd.min(self.max_change_index())
        }
    }

    /// Advance `next_receive_index` (even) and `next_change_index` (odd) monotonically past
    /// the highest used index observed in history or the UTXO set, matching single-sig BIP-44
    /// gap discovery. Returns `true` if either cursor changed.
    pub fn advance_indices_past_used(&mut self, used_indices: &BTreeSet<u32>) -> bool {
        if !self.is_rotating() {
            return false;
        }
        let pool = self.pool_size();
        let max_recv = self.max_receive_index();
        let max_chg = self.max_change_index();
        let prev_recv = self.next_receive_index;
        let prev_chg = self.next_change_index;

        let mut recv = (self.next_receive_index & !1).min(max_recv);
        let mut chg = if !self.next_change_index.is_multiple_of(2) {
            self.next_change_index
        } else {
            self.next_change_index.saturating_add(1)
        }
        .min(max_chg);

        if let Some(last_rx) = used_indices
            .iter()
            .copied()
            .filter(|&i| i < pool && i.is_multiple_of(2))
            .max()
        {
            let candidate = last_rx.saturating_add(2).min(max_recv);
            if candidate > recv {
                recv = candidate;
            }
        }
        if let Some(last_chg) = used_indices
            .iter()
            .copied()
            .filter(|&i| i < pool && !i.is_multiple_of(2))
            .max()
        {
            let candidate = last_chg.saturating_add(2).min(max_chg);
            if candidate > chg {
                chg = candidate;
            }
        }

        self.next_receive_index = recv;
        self.next_change_index = chg;
        self.next_receive_index != prev_recv || self.next_change_index != prev_chg
    }

    /// Monotonically advance `next_change_index` past `used_change_idx` after generating a
    /// rotating multisig change output so consecutive proposals never reuse a change address.
    /// Returns `true` if `next_change_index` changed.
    pub fn advance_change_index_after_use(&mut self, used_change_idx: u32) -> bool {
        if !self.is_rotating() {
            return false;
        }
        let max_chg = self.max_change_index();
        let candidate = if !used_change_idx.is_multiple_of(2) {
            used_change_idx.saturating_add(2)
        } else {
            used_change_idx.saturating_add(1)
        }
        .min(max_chg);
        let next = self.current_change_index().max(candidate);
        if next != self.next_change_index {
            self.next_change_index = next;
            true
        } else {
            false
        }
    }

    /// Find the lowest unused even receive index (`>= current_receive_index()`) not present in
    /// `used_hashes`. For single-address vaults (`pool_size == 1`), returns `0`.
    pub fn next_unused_receive_index(&self, used_hashes: &BTreeSet<Hash32>) -> ScrupleResult<u32> {
        if !self.is_rotating() {
            return Ok(0);
        }
        let pool = self.pool_size();
        let pools: Vec<Vec<[u8; PK_LEN]>> = self
            .cosigners
            .iter()
            .map(|c| c.decode_pubkey_pool())
            .collect::<ScrupleResult<_>>()?;
        let mut idx = self.current_receive_index();
        while idx < pool {
            let pks: Vec<[u8; PK_LEN]> = pools.iter().map(|p| p[idx as usize]).collect();
            let hash = MultisigDescriptor::new(self.threshold, pks)?.addr_hash()?;
            if !used_hashes.contains(&hash) {
                return Ok(idx);
            }
            idx = idx.saturating_add(2);
        }
        Ok(self.max_receive_index())
    }

    /// Find the lowest unused odd change index (`>= current_change_index()`) not present in
    /// `used_hashes`. For single-address vaults (`pool_size == 1`), returns `0`.
    pub fn next_unused_change_index(&self, used_hashes: &BTreeSet<Hash32>) -> ScrupleResult<u32> {
        if !self.is_rotating() {
            return Ok(0);
        }
        let pool = self.pool_size();
        let pools: Vec<Vec<[u8; PK_LEN]>> = self
            .cosigners
            .iter()
            .map(|c| c.decode_pubkey_pool())
            .collect::<ScrupleResult<_>>()?;
        let mut idx = self.current_change_index();
        while idx < pool {
            let pks: Vec<[u8; PK_LEN]> = pools.iter().map(|p| p[idx as usize]).collect();
            let hash = MultisigDescriptor::new(self.threshold, pks)?.addr_hash()?;
            if !used_hashes.contains(&hash) {
                return Ok(idx);
            }
            idx = idx.saturating_add(2);
        }
        Ok(self.max_change_index())
    }

    /// Derive `(index, addr_hash, MultisigDescriptor)` for every index in `start..end.min(pool_size)`.
    pub fn descriptors_in_range(
        &self,
        start: u32,
        end: u32,
    ) -> ScrupleResult<Vec<(u32, Hash32, MultisigDescriptor)>> {
        let pools: Vec<Vec<[u8; PK_LEN]>> = self
            .cosigners
            .iter()
            .map(|c| c.decode_pubkey_pool())
            .collect::<ScrupleResult<_>>()?;
        let pool_len = pools.first().map(|p| p.len()).unwrap_or(0);
        let lo = (start as usize).min(pool_len);
        let hi = (end as usize).min(pool_len);
        if lo >= hi {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(hi - lo);
        for idx in lo..hi {
            let pks: Vec<[u8; PK_LEN]> = pools.iter().map(|p| p[idx]).collect();
            let desc = MultisigDescriptor::new(self.threshold, pks)?;
            let hash = desc.addr_hash()?;
            out.push((idx as u32, hash, desc));
        }
        Ok(out)
    }

    /// Derive `(index, addr_hash, MultisigDescriptor)` for every index in `0..limit.min(pool_size)`.
    pub fn all_descriptors_up_to(
        &self,
        limit: u32,
    ) -> ScrupleResult<Vec<(u32, Hash32, MultisigDescriptor)>> {
        self.descriptors_in_range(0, limit)
    }

    /// Collect every trusted address hash owned by this vault across its active pool.
    pub fn all_addr_hashes(&self) -> ScrupleResult<BTreeSet<Hash32>> {
        Ok(self
            .all_descriptors_up_to(self.pool_size())?
            .into_iter()
            .map(|(_, h, _)| h)
            .collect())
    }
}

/// Deterministic `scruple-vault-backup-v1` BLAKE3 checksum matching `scruple` & `scruple-android`.
pub fn compute_vault_backup_checksum(
    network: Network,
    vault: &MultisigVault,
) -> ScrupleResult<String> {
    vault.validate()?;
    let mut h = blake3::Hasher::new();
    h.update(b"scruple-vault-backup-v1");
    h.update(&[network_to_wire(network)]);
    h.update(&vault.threshold.to_le_bytes());
    h.update(&vault.account.to_le_bytes());
    h.update(&(vault.cosigners.len() as u32).to_le_bytes());
    h.update(&vault.pool_size().to_le_bytes());
    for c in &vault.cosigners {
        let pool = c.decode_pubkey_pool()?;
        for pk in &pool {
            h.update(pk);
        }
        let reserve = c.decode_backup_reserve()?;
        h.update(&(reserve.len() as u32).to_le_bytes());
        for pk in &reserve {
            h.update(pk);
        }
    }
    Ok(hex::encode(h.finalize().as_bytes()))
}

/// Self-verifying zero-secret public vault configuration backup (`.scruple-vault.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultBackupConfig {
    pub format: String,
    pub network: String,
    pub vault: MultisigVault,
    pub security_code: String,
    pub checksum_hex: String,
}

impl VaultBackupConfig {
    pub fn from_vault(network: Network, vault: &MultisigVault) -> ScrupleResult<Self> {
        vault.validate()?;
        let security_code = vault.security_code(network)?;
        let checksum_hex = compute_vault_backup_checksum(network, vault)?;
        Ok(Self {
            format: VAULT_BACKUP_FORMAT_V1.to_string(),
            network: network_config_name(network).to_string(),
            vault: vault.clone(),
            security_code,
            checksum_hex,
        })
    }

    pub fn to_json_pretty(&self) -> ScrupleResult<String> {
        serde_json::to_string_pretty(self).map_err(|e| ScrupleError::InvalidArgument(e.to_string()))
    }

    pub fn from_json(json: &str) -> ScrupleResult<Self> {
        if json.len() > MAX_VAULT_BACKUP_FILE_BYTES {
            return Err(ScrupleError::InvalidArgument(format!(
                "vault backup JSON exceeds maximum allowed size ({} > {MAX_VAULT_BACKUP_FILE_BYTES} bytes)",
                json.len()
            )));
        }
        serde_json::from_str(json).map_err(|e| ScrupleError::InvalidArgument(e.to_string()))
    }

    /// Validate format, network, vault invariants, every SQIsign public key curve,
    /// security code, and `scruple-vault-backup-v1` BLAKE3 checksum.
    pub fn into_validated_vault(self, expected_network: Network) -> ScrupleResult<MultisigVault> {
        if self.format != VAULT_BACKUP_FORMAT_V1 {
            return Err(ScrupleError::InvalidArgument(format!(
                "unsupported vault backup format {:?} (expected {VAULT_BACKUP_FORMAT_V1:?})",
                self.format
            )));
        }
        let cfg_net = parse_network_config_name(&self.network)?;
        if cfg_net != expected_network {
            return Err(ScrupleError::NetworkMismatch {
                expected: expected_network.to_string(),
                actual: cfg_net.to_string(),
            });
        }
        self.vault.validate()?;
        let expected_code = self.vault.security_code(expected_network)?;
        if self.security_code.trim() != expected_code {
            return Err(ScrupleError::InvalidArgument(format!(
                "vault backup security code mismatch (got {:?}, expected {expected_code:?})",
                self.security_code
            )));
        }
        let expected_checksum = compute_vault_backup_checksum(expected_network, &self.vault)?;
        if !self
            .checksum_hex
            .trim()
            .eq_ignore_ascii_case(&expected_checksum)
        {
            return Err(ScrupleError::InvalidArgument(
                "vault backup checksum mismatch (file corrupted or modified)".into(),
            ));
        }

        type DecodedCosignerKeys = (Vec<[u8; PK_LEN]>, Vec<[u8; PK_LEN]>);
        let mut decoded_cosigners: Vec<DecodedCosignerKeys> =
            Vec::with_capacity(self.vault.cosigners.len());
        let mut total_pubkeys: usize = 0;
        for c in &self.vault.cosigners {
            let pool = c.decode_pubkey_pool()?;
            let reserve = c.decode_backup_reserve()?;
            total_pubkeys = total_pubkeys
                .saturating_add(pool.len())
                .saturating_add(reserve.len());
            if total_pubkeys > MAX_VAULT_TOTAL_PUBKEYS {
                return Err(ScrupleError::InvalidArgument(format!(
                    "vault total public keys {total_pubkeys} exceeds max {MAX_VAULT_TOTAL_PUBKEYS}"
                )));
            }
            decoded_cosigners.push((pool, reserve));
        }
        for (pool, reserve) in &decoded_cosigners {
            for pk in pool {
                validate_public_key_curve(pk)
                    .map_err(|e| ScrupleError::Crypto(format!("invalid SQIsign pubkey: {e}")))?;
            }
            for pk in reserve {
                validate_public_key_curve(pk).map_err(|e| {
                    ScrupleError::Crypto(format!("invalid reserve SQIsign pubkey: {e}"))
                })?;
            }
        }
        Ok(self.vault)
    }
}

/// Summary of a saved watch-only or cosigned multisig vault for UI display (zero secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultisigVaultSummary {
    pub id: String,
    pub name: String,
    pub threshold: u8,
    pub total_cosigners: usize,
    pub pool_size: u32,
    pub account: u32,
    pub bech32m_address: String,
    pub security_code: String,
    pub is_local_cosigner: bool,
    pub balance_grains: u64,
    pub utxo_count: usize,
    pub cosigner_labels: Vec<String>,
}

/// A single collected SQIsign signature attached to a [`PartialTx`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialSig {
    pub addr_hash_hex: String,
    pub pubkey_hex: String,
    pub sig_hex: String,
}

/// A single input `OutPoint` structurally bound to its spent [`Utxo`] inside a [`PartialTx`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartialInput {
    pub outpoint: OutPoint,
    pub utxo: Utxo,
}

/// Inspected output entry of a [`PartialTx`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialTxOutputInspection {
    pub addr_version: u8,
    pub addr_hash_hex: String,
    pub address_bech32m: String,
    pub amount_grains: u64,
    /// `true` ONLY when this output pays a trusted locally-saved vault address hash —
    /// NEVER inferred from untrusted `PartialTx.multisig_descriptors`!
    pub is_vault_change: bool,
}

/// Per-address signature progress for a [`PartialTx`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialTxSigProgress {
    pub address_bech32m: String,
    pub addr_hash_hex: String,
    pub valid_sigs: usize,
    pub required_sigs: usize,
}

/// Complete human-auditable inspection result for an offline [`PartialTx`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialTxInspection {
    pub txid_hex: String,
    pub sighash_hex: String,
    pub estimated_bytes: usize,
    pub total_in_grains: u64,
    pub total_out_grains: u64,
    pub fee_grains: u64,
    pub high_fee_warning: bool,
    pub outputs: Vec<PartialTxOutputInspection>,
    pub sig_progress: Vec<PartialTxSigProgress>,
    pub is_ready_to_finalize: bool,
}

/// Offline-cosignable unsigned transaction bundle (`partial.json`), schema-compatible with
/// `scruple` & `scruple-android`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartialTx {
    pub spent_inputs: Vec<PartialInput>,
    pub outputs: Vec<Output>,
    pub multisig_descriptors: Vec<MultisigDescriptor>,
    #[serde(default)]
    pub signatures: Vec<PartialSig>,
}

fn decode_partial_sig(ps: &PartialSig) -> Option<(Hash32, [u8; PK_LEN], [u8; SIG_LEN])> {
    let ah: Hash32 = hex::decode(ps.addr_hash_hex.trim()).ok()?.try_into().ok()?;
    let pk: [u8; PK_LEN] = hex::decode(ps.pubkey_hex.trim()).ok()?.try_into().ok()?;
    let sig: [u8; SIG_LEN] = hex::decode(ps.sig_hex.trim()).ok()?.try_into().ok()?;
    Some((ah, pk, sig))
}

fn has_valid_partial_sig(
    signatures: &[PartialSig],
    expected_addr_hash: &Hash32,
    expected_pk: &[u8; PK_LEN],
    sighash: &Hash32,
) -> bool {
    for ps in signatures {
        let Some((ah, pk, sig)) = decode_partial_sig(ps) else {
            continue;
        };
        if &ah == expected_addr_hash
            && &pk == expected_pk
            && verify_signature(&pk, sighash, &sig).is_ok()
        {
            return true;
        }
    }
    false
}

impl PartialTx {
    /// Parse a `PartialTx` JSON string, enforcing `MAX_PARTIAL_TX_FILE_BYTES` (4 MiB) and
    /// validating all structural, canonical-ordering, value, descriptor, and signature caps.
    pub fn from_json(json: &str) -> ScrupleResult<Self> {
        if json.len() > MAX_PARTIAL_TX_FILE_BYTES {
            return Err(ScrupleError::InvalidArgument(format!(
                "PartialTx JSON exceeds maximum allowed size ({} > {MAX_PARTIAL_TX_FILE_BYTES} bytes)",
                json.len()
            )));
        }
        let partial: Self = serde_json::from_str(json)
            .map_err(|e| ScrupleError::InvalidArgument(e.to_string()))?;
        partial.validate()?;
        Ok(partial)
    }

    pub fn to_json_pretty(&self) -> ScrupleResult<String> {
        self.validate()?;
        serde_json::to_string_pretty(self).map_err(|e| ScrupleError::InvalidArgument(e.to_string()))
    }

    pub fn inputs(&self) -> Vec<OutPoint> {
        self.spent_inputs.iter().map(|i| i.outpoint).collect()
    }

    pub fn spent_utxos(&self) -> Vec<Utxo> {
        self.spent_inputs.iter().map(|i| i.utxo.clone()).collect()
    }

    pub fn validate(&self) -> ScrupleResult<()> {
        self.validate_and_measure().map(|_| ())
    }

    pub fn estimated_final_tx_bytes(&self) -> ScrupleResult<usize> {
        self.validate_and_measure()
    }

    fn validate_and_measure(&self) -> ScrupleResult<usize> {
        if self.spent_inputs.is_empty() || self.spent_inputs.len() > MAX_TX_IO {
            return Err(ScrupleError::InvalidArgument(format!(
                "input count {} out of range 1..={MAX_TX_IO}",
                self.spent_inputs.len()
            )));
        }
        if self.outputs.is_empty() || self.outputs.len() > MAX_STANDARD_TX_OUTPUTS {
            return Err(ScrupleError::InvalidArgument(format!(
                "output count {} out of range 1..={MAX_STANDARD_TX_OUTPUTS}",
                self.outputs.len()
            )));
        }
        for w in self.spent_inputs.windows(2) {
            if w[0].outpoint >= w[1].outpoint {
                return Err(ScrupleError::InvalidArgument(
                    "PartialTx spent_inputs must be strictly sorted ascending by outpoint".into(),
                ));
            }
        }
        for w in self.outputs.windows(2) {
            if w[0] > w[1] {
                return Err(ScrupleError::InvalidArgument(
                    "PartialTx outputs must be canonically sorted".into(),
                ));
            }
        }

        let mut total_out: u64 = 0;
        for out in &self.outputs {
            if !is_supported_addr_version(out.addr_version) {
                return Err(ScrupleError::InvalidArgument(format!(
                    "unsupported output address version {}",
                    out.addr_version
                )));
            }
            if out.amount < L1_DUST_FLOOR_GRAINS {
                return Err(ScrupleError::InvalidArgument(format!(
                    "output amount {} is below dust floor {L1_DUST_FLOOR_GRAINS}",
                    out.amount
                )));
            }
            total_out = total_out
                .checked_add(out.amount)
                .ok_or_else(|| ScrupleError::InvalidArgument("output sum overflow".into()))?;
        }

        let mut total_in: u64 = 0;
        let mut required_addrs: BTreeSet<(u8, Hash32)> = BTreeSet::new();
        for inp in &self.spent_inputs {
            if !is_supported_addr_version(inp.utxo.output.addr_version) {
                return Err(ScrupleError::InvalidArgument(format!(
                    "unsupported spent UTXO address version {}",
                    inp.utxo.output.addr_version
                )));
            }
            total_in = total_in
                .checked_add(inp.utxo.output.amount)
                .ok_or_else(|| ScrupleError::InvalidArgument("input sum overflow".into()))?;
            required_addrs.insert((inp.utxo.output.addr_version, inp.utxo.output.addr_hash));
        }
        if total_in < total_out {
            return Err(ScrupleError::InvalidArgument(format!(
                "insufficient input value ({total_in} < {total_out})"
            )));
        }

        let mut desc_map: BTreeMap<Hash32, &MultisigDescriptor> = BTreeMap::new();
        for desc in &self.multisig_descriptors {
            desc.validate()?;
            let h = desc.addr_hash()?;
            if !required_addrs.contains(&(ADDR_VERSION_MULTISIG_SQISIGN_L1, h)) {
                return Err(ScrupleError::InvalidArgument(format!(
                    "unreferenced multisig descriptor for hash {}",
                    hex::encode(h)
                )));
            }
            if let Some(prev) = desc_map.get(&h) {
                if *prev != desc {
                    return Err(ScrupleError::InvalidArgument(
                        "conflicting multisig descriptors for same address hash".into(),
                    ));
                }
            } else {
                desc_map.insert(h, desc);
            }
        }

        let mut auth_bytes: usize = 0;
        let mut required_signer_slots: usize = 0;
        for &(ver, hash) in &required_addrs {
            if ver == ADDR_VERSION_SQISIGN_L1 {
                auth_bytes = auth_bytes.saturating_add(MIN_TX_AUTH_BYTES);
                required_signer_slots = required_signer_slots.saturating_add(1);
            } else {
                let desc = desc_map.get(&hash).ok_or_else(|| {
                    ScrupleError::InvalidArgument(format!(
                        "missing multisig descriptor for hash {}",
                        hex::encode(hash)
                    ))
                })?;
                auth_bytes = auth_bytes.saturating_add(desc.auth_encoded_len());
                required_signer_slots = required_signer_slots.saturating_add(desc.pubkeys.len());
            }
        }

        let max_signatures = required_signer_slots.min(MAX_PARTIAL_TX_SIGNATURES);
        if self.signatures.len() > max_signatures {
            return Err(ScrupleError::InvalidArgument(format!(
                "PartialTx signature count {} exceeds maximum allowed {max_signatures} for this transaction",
                self.signatures.len()
            )));
        }
        let mut seen_sig_keys: HashSet<(String, String)> =
            HashSet::with_capacity(self.signatures.len());
        for ps in &self.signatures {
            let key = (
                ps.addr_hash_hex.trim().to_ascii_lowercase(),
                ps.pubkey_hex.trim().to_ascii_lowercase(),
            );
            if !seen_sig_keys.insert(key) {
                return Err(ScrupleError::InvalidArgument(
                    "PartialTx contains duplicate (addr_hash_hex, pubkey_hex) signature entry"
                        .into(),
                ));
            }
        }

        let unsigned = self.unsigned_tx();
        let mut enc = Encoder::with_capacity(256);
        unsigned.encode_body(&mut enc);
        enc.write_varint(required_addrs.len() as u64);
        let exact_size = enc.as_slice().len().saturating_add(auth_bytes);
        if exact_size > MAX_TX_SIZE {
            return Err(ScrupleError::InvalidArgument(format!(
                "transaction size {exact_size} bytes exceeds MAX_TX_SIZE ({MAX_TX_SIZE})"
            )));
        }
        Ok(exact_size)
    }

    pub fn new_custom(
        selected_utxos: &[(OutPoint, Utxo)],
        mut outputs: Vec<Output>,
        multisig_descriptors: Vec<MultisigDescriptor>,
    ) -> ScrupleResult<Self> {
        let mut seen_ops: HashSet<OutPoint> = HashSet::new();
        let mut spent_inputs: Vec<PartialInput> = Vec::new();
        for (op, u) in selected_utxos {
            if seen_ops.insert(*op) {
                spent_inputs.push(PartialInput {
                    outpoint: *op,
                    utxo: u.clone(),
                });
            }
        }
        spent_inputs.sort_by_key(|i| i.outpoint);
        outputs.sort();

        let mut desc_map: BTreeMap<Hash32, MultisigDescriptor> = BTreeMap::new();
        for desc in multisig_descriptors {
            desc.validate()?;
            let h = desc.addr_hash()?;
            if let Some(prev) = desc_map.get(&h) {
                if *prev != desc {
                    return Err(ScrupleError::InvalidArgument(
                        "conflicting multisig descriptors for same address hash".into(),
                    ));
                }
            } else {
                desc_map.insert(h, desc);
            }
        }

        let partial = Self {
            spent_inputs,
            outputs,
            multisig_descriptors: desc_map.into_values().collect(),
            signatures: Vec::new(),
        };
        partial.validate()?;
        Ok(partial)
    }

    /// Propose a canonical multisig spend across one or more descriptors belonging to a vault,
    /// using fixed-point byte-rate fee calculation and refusing to burn `>= DUST_FLOOR` change on
    /// `MAX_TX_SIZE` overflow.
    pub fn propose_for_vault(
        descriptors_by_hash: &BTreeMap<Hash32, MultisigDescriptor>,
        change_addr_hash: Hash32,
        spendable: &[(OutPoint, Utxo)],
        recipient_version: u8,
        recipient_hash: Hash32,
        amount_grains: u64,
        fee_rate_grains_per_byte: u64,
    ) -> ScrupleResult<Self> {
        if descriptors_by_hash.is_empty() {
            return Err(ScrupleError::InvalidArgument(
                "no multisig descriptors supplied for vault spend".into(),
            ));
        }
        if !is_supported_addr_version(recipient_version) {
            return Err(ScrupleError::InvalidArgument(format!(
                "unsupported recipient address version {recipient_version}"
            )));
        }
        if amount_grains < L1_DUST_FLOOR_GRAINS {
            return Err(ScrupleError::InvalidArgument(format!(
                "send amount {amount_grains} is below dust floor {L1_DUST_FLOOR_GRAINS}"
            )));
        }

        let mut seen_ops: HashSet<OutPoint> = HashSet::new();
        let mut owned: Vec<(OutPoint, Utxo)> = Vec::new();
        for (op, u) in spendable {
            if !seen_ops.insert(*op) {
                continue;
            }
            if u.output.addr_version == ADDR_VERSION_MULTISIG_SQISIGN_L1
                && descriptors_by_hash.contains_key(&u.output.addr_hash)
                && u.output.amount > 0
            {
                owned.push((*op, u.clone()));
            }
        }
        if owned.is_empty() {
            return Err(ScrupleError::InsufficientFunds {
                required: amount_grains,
                available: 0,
            });
        }
        owned.sort_by(|(op_a, ua), (op_b, ub)| {
            ub.output
                .amount
                .cmp(&ua.output.amount)
                .then_with(|| op_a.cmp(op_b))
        });

        let eff_rate = fee_rate_grains_per_byte.max(MIN_RELAY_FEE_PER_BYTE);
        let exact_bytes = |sel: &[(OutPoint, Utxo)], outs: &[Output]| -> usize {
            let mut uniq: BTreeSet<Hash32> = BTreeSet::new();
            for (_, u) in sel {
                uniq.insert(u.output.addr_hash);
            }
            let auth_len: usize = uniq
                .iter()
                .filter_map(|h| descriptors_by_hash.get(h))
                .map(|d| d.auth_encoded_len())
                .sum();
            let mut sorted_in: Vec<OutPoint> = sel.iter().map(|(op, _)| *op).collect();
            sorted_in.sort();
            let mut enc = Encoder::with_capacity(256);
            enc.write_u8(0);
            enc.write_varint(sorted_in.len() as u64);
            for inp in &sorted_in {
                inp.encode(&mut enc);
            }
            enc.write_varint(outs.len() as u64);
            for out in outs {
                out.encode(&mut enc);
            }
            enc.write_varint(uniq.len() as u64);
            enc.as_slice().len().saturating_add(auth_len)
        };

        let out_recip = Output {
            addr_version: recipient_version,
            addr_hash: recipient_hash,
            amount: amount_grains,
        };
        let mut picked: Vec<(OutPoint, Utxo)> = Vec::new();
        let mut total_in: u64 = 0;

        for item in owned {
            total_in = total_in
                .checked_add(item.1.output.amount)
                .ok_or_else(|| ScrupleError::InvalidArgument("input sum overflow".into()))?;
            picked.push(item);
            if picked.len() > MAX_TX_IO {
                return Err(ScrupleError::InvalidArgument(format!(
                    "transaction requires {} inputs, exceeding MAX_TX_IO ({MAX_TX_IO})",
                    picked.len()
                )));
            }
            if total_in < amount_grains {
                continue;
            }
            let mut two_out_blocked = false;
            if total_in > amount_grains {
                let mut chg_est = total_in - amount_grains;
                for _ in 0..4 {
                    let outs2 = [
                        out_recip.clone(),
                        Output {
                            addr_version: ADDR_VERSION_MULTISIG_SQISIGN_L1,
                            addr_hash: change_addr_hash,
                            amount: chg_est,
                        },
                    ];
                    let b2 = exact_bytes(&picked, &outs2);
                    if b2 > MAX_TX_SIZE {
                        two_out_blocked = true;
                        break;
                    }
                    let fee = (b2 as u64).saturating_mul(eff_rate);
                    if let Some(target) = amount_grains.checked_add(fee)
                        && total_in >= target
                    {
                        let rem = total_in - target;
                        if rem >= L1_DUST_FLOOR_GRAINS {
                            let outs_check = [
                                out_recip.clone(),
                                Output {
                                    addr_version: ADDR_VERSION_MULTISIG_SQISIGN_L1,
                                    addr_hash: change_addr_hash,
                                    amount: rem,
                                },
                            ];
                            let actual_b = exact_bytes(&picked, &outs_check);
                            if actual_b <= b2 {
                                if actual_b == b2 || rem == chg_est {
                                    let used_descs = collect_used_descs(&picked, descriptors_by_hash);
                                    return Self::new_custom(
                                        &picked,
                                        outs_check.to_vec(),
                                        used_descs,
                                    );
                                }
                                chg_est = rem;
                                continue;
                            }
                        }
                    }
                    break;
                }
            }
            let b1 = exact_bytes(&picked, std::slice::from_ref(&out_recip));
            if b1 > MAX_TX_SIZE {
                return Err(ScrupleError::InvalidArgument(format!(
                    "transaction size {b1} bytes exceeds MAX_TX_SIZE ({MAX_TX_SIZE})"
                )));
            }
            let req_fee = (b1 as u64).saturating_mul(eff_rate);
            if total_in >= amount_grains.saturating_add(req_fee) {
                let absorbed = total_in - amount_grains - req_fee;
                if two_out_blocked && absorbed >= L1_DUST_FLOOR_GRAINS {
                    return Err(ScrupleError::InvalidArgument(format!(
                        "adding multisig change exceeds MAX_TX_SIZE ({MAX_TX_SIZE}); refusing to burn {absorbed} grains as excess fee"
                    )));
                }
                if absorbed < L1_DUST_FLOOR_GRAINS {
                    let used_descs = collect_used_descs(&picked, descriptors_by_hash);
                    return Self::new_custom(&picked, vec![out_recip], used_descs);
                }
            }
        }

        Err(ScrupleError::InsufficientFunds {
            required: amount_grains,
            available: total_in,
        })
    }

    pub fn unsigned_tx(&self) -> Transaction {
        Transaction {
            coinbase_height: None,
            inputs: self.inputs(),
            outputs: self.outputs.clone(),
            auth: Vec::new(),
        }
    }

    pub fn txid(&self) -> Hash32 {
        self.unsigned_tx().txid()
    }

    pub fn sighash(&self) -> ScrupleResult<Hash32> {
        self.validate()?;
        let spent = self.spent_utxos();
        self.unsigned_tx()
            .sighash(&spent)
            .map_err(ScrupleError::Crypto)
    }

    /// Inspect this `PartialTx` for cosigner review.
    ///
    /// **CRITICAL SECURITY INVARIANT**: Change outputs are classified as `is_vault_change = true`
    /// STRICTLY by membership in caller-supplied `trusted_local_vault_hashes` — NEVER from
    /// untrusted `self.multisig_descriptors`!
    pub fn inspect(
        &self,
        network: Network,
        trusted_local_vault_hashes: &BTreeSet<Hash32>,
    ) -> ScrupleResult<PartialTxInspection> {
        let sighash = self.sighash()?;
        let txid = self.txid();
        let estimated_bytes = self.estimated_final_tx_bytes()?;

        let total_in_grains: u64 = self.spent_inputs.iter().try_fold(0u64, |acc, inp| {
            acc.checked_add(inp.utxo.output.amount)
                .ok_or_else(|| ScrupleError::InvalidArgument("input sum overflow".into()))
        })?;

        let mut total_out_grains: u64 = 0;
        let mut external_out_grains: u64 = 0;
        let mut outputs = Vec::with_capacity(self.outputs.len());
        for o in &self.outputs {
            total_out_grains = total_out_grains
                .checked_add(o.amount)
                .ok_or_else(|| ScrupleError::InvalidArgument("output sum overflow".into()))?;
            let is_vault_change = o.addr_version == ADDR_VERSION_MULTISIG_SQISIGN_L1
                && trusted_local_vault_hashes.contains(&o.addr_hash);
            if !is_vault_change {
                external_out_grains = external_out_grains.saturating_add(o.amount);
            }
            outputs.push(PartialTxOutputInspection {
                addr_version: o.addr_version,
                addr_hash_hex: hex::encode(o.addr_hash),
                address_bech32m: format_address_bech32m(network, o.addr_version, &o.addr_hash),
                amount_grains: o.amount,
                is_vault_change,
            });
        }

        let fee_grains = total_in_grains.saturating_sub(total_out_grains);
        let spend_base = if external_out_grains > 0 {
            external_out_grains
        } else {
            total_out_grains
        };
        let high_fee_warning = is_high_fee(fee_grains, spend_base);

        let mut desc_map: BTreeMap<Hash32, &MultisigDescriptor> = BTreeMap::new();
        for d in &self.multisig_descriptors {
            d.validate()?;
            desc_map.insert(d.addr_hash()?, d);
        }
        let mut required: BTreeSet<(u8, Hash32)> = BTreeSet::new();
        for inp in &self.spent_inputs {
            required.insert((inp.utxo.output.addr_version, inp.utxo.output.addr_hash));
        }
        let parsed_sigs: Vec<(Hash32, [u8; PK_LEN], [u8; SIG_LEN])> = self
            .signatures
            .iter()
            .filter_map(decode_partial_sig)
            .collect();

        let mut sig_progress = Vec::with_capacity(required.len());
        let mut is_ready_to_finalize = true;
        for (ver, hash) in required {
            let (valid_sigs, required_sigs) = if ver == ADDR_VERSION_MULTISIG_SQISIGN_L1 {
                let mut valid_idxs: BTreeSet<u8> = BTreeSet::new();
                let need = if let Some(desc) = desc_map.get(&hash) {
                    for &(ah, pk, sig) in &parsed_sigs {
                        if ah != hash {
                            continue;
                        }
                        if let Ok(pos) = desc.pubkeys.binary_search(&pk) {
                            let idx = pos as u8;
                            if !valid_idxs.contains(&idx)
                                && verify_signature(&pk, &sighash, &sig).is_ok()
                            {
                                valid_idxs.insert(idx);
                            }
                        }
                    }
                    desc.threshold as usize
                } else {
                    0
                };
                (valid_idxs.len(), need)
            } else {
                let mut found = false;
                for &(ah, pk, sig) in &parsed_sigs {
                    if ah == hash
                        && address_hash_from_pubkey(&pk) == hash
                        && verify_signature(&pk, &sighash, &sig).is_ok()
                    {
                        found = true;
                        break;
                    }
                }
                (usize::from(found), 1)
            };
            if valid_sigs < required_sigs {
                is_ready_to_finalize = false;
            }
            sig_progress.push(PartialTxSigProgress {
                address_bech32m: format_address_bech32m(network, ver, &hash),
                addr_hash_hex: hex::encode(hash),
                valid_sigs,
                required_sigs,
            });
        }

        Ok(PartialTxInspection {
            txid_hex: hex::encode(txid),
            sighash_hex: hex::encode(sighash),
            estimated_bytes,
            total_in_grains,
            total_out_grains,
            fee_grains,
            high_fee_warning,
            outputs,
            sig_progress,
            is_ready_to_finalize,
        })
    }

    fn prune_extraneous_partial_sigs(&mut self) {
        let mut required_v1: BTreeSet<Hash32> = BTreeSet::new();
        let mut required_v2: BTreeSet<Hash32> = BTreeSet::new();
        for inp in &self.spent_inputs {
            if inp.utxo.output.addr_version == ADDR_VERSION_SQISIGN_L1 {
                required_v1.insert(inp.utxo.output.addr_hash);
            } else if inp.utxo.output.addr_version == ADDR_VERSION_MULTISIG_SQISIGN_L1 {
                required_v2.insert(inp.utxo.output.addr_hash);
            }
        }
        let mut desc_map: BTreeMap<Hash32, MultisigDescriptor> = BTreeMap::new();
        for d in &self.multisig_descriptors {
            if let Ok(h) = d.addr_hash() {
                desc_map.insert(h, d.clone());
            }
        }
        self.signatures.retain(|s| {
            let Some((ah, pk, _)) = decode_partial_sig(s) else {
                return false;
            };
            (required_v1.contains(&ah) && address_hash_from_pubkey(&pk) == ah)
                || (required_v2.contains(&ah)
                    && desc_map
                        .get(&ah)
                        .is_some_and(|d| d.pubkeys.binary_search(&pk).is_ok()))
        });
    }

    /// Offline-sign this `PartialTx` with any matching `scruple-ms-hd-v1` cosigner key
    /// (covering saved `known_vaults` AND default `(account=0, index=0)`) and any matching
    /// `scruple-hd-v1` single-sig input key from `single_sig_indices`.
    pub fn sign_with_seed(
        &mut self,
        master_seed: &[u8; 64],
        network: Network,
        known_vaults: &[MultisigVault],
        single_sig_indices: &[u32],
    ) -> ScrupleResult<usize> {
        let sighash = self.sighash()?;

        let mut desc_map: BTreeMap<Hash32, MultisigDescriptor> = BTreeMap::new();
        for d in &self.multisig_descriptors {
            d.validate()?;
            desc_map.insert(d.addr_hash()?, d.clone());
        }

        // Build lookup `(pubkey -> (account, index))` for this seed across saved vaults + (0, 0).
        let mut ms_lookup: HashMap<[u8; PK_LEN], (u32, u32)> = HashMap::new();
        let pk_0_0 = derive_multisig_pubkey(master_seed, 0, 0);
        ms_lookup.insert(pk_0_0, (0, 0));

        for vault in known_vaults {
            let my_pk0 = if vault.account == 0 {
                pk_0_0
            } else {
                derive_multisig_pubkey(master_seed, vault.account, 0)
            };
            ms_lookup.entry(my_pk0).or_insert((vault.account, 0));
            for c in &vault.cosigners {
                if c.pubkey_bytes().ok() == Some(my_pk0)
                    && let Ok(pool) = c.decode_pubkey_pool()
                {
                    for (idx, pk) in pool.into_iter().enumerate() {
                        ms_lookup.entry(pk).or_insert((vault.account, idx as u32));
                    }
                }
            }
        }

        let mut required_addrs: BTreeSet<(u8, Hash32)> = BTreeSet::new();
        for inp in &self.spent_inputs {
            required_addrs.insert((inp.utxo.output.addr_version, inp.utxo.output.addr_hash));
        }

        let mut added = 0usize;
        for (ver, addr_hash) in required_addrs {
            let addr_hex = hex::encode(addr_hash);
            if ver == ADDR_VERSION_SQISIGN_L1 {
                for &hd_idx in single_sig_indices {
                    let (_, pk, sk, derived_hash) = derive_l1_keypair(master_seed, network, hd_idx);
                    if derived_hash != addr_hash {
                        continue;
                    }
                    if !has_valid_partial_sig(&self.signatures, &addr_hash, &pk, &sighash) {
                        let pk_hex = hex::encode(pk);
                        self.prune_extraneous_partial_sigs();
                        self.signatures.retain(|s| {
                            !(s.addr_hash_hex.trim().eq_ignore_ascii_case(&addr_hex)
                                && s.pubkey_hex.trim().eq_ignore_ascii_case(&pk_hex))
                        });
                        let sig = sign_message_checked(&pk, &sk, &sighash)
                            .map_err(ScrupleError::Crypto)?;
                        self.signatures.push(PartialSig {
                            addr_hash_hex: addr_hex.clone(),
                            pubkey_hex: pk_hex,
                            sig_hex: hex::encode(sig),
                        });
                        added += 1;
                    }
                    break;
                }
            } else if ver == ADDR_VERSION_MULTISIG_SQISIGN_L1
                && let Some(desc) = desc_map.get(&addr_hash)
            {
                for pk in &desc.pubkeys {
                    if let Some(&(account, idx)) = ms_lookup.get(pk)
                        && !has_valid_partial_sig(&self.signatures, &addr_hash, pk, &sighash)
                    {
                        let (derived_pk, sk) = derive_multisig_keypair(master_seed, account, idx);
                        if &derived_pk == pk {
                            let pk_hex = hex::encode(pk);
                            self.prune_extraneous_partial_sigs();
                            self.signatures.retain(|s| {
                                !(s.addr_hash_hex.trim().eq_ignore_ascii_case(&addr_hex)
                                    && s.pubkey_hex.trim().eq_ignore_ascii_case(&pk_hex))
                            });
                            let sig = sign_message_checked(pk, &sk, &sighash)
                                .map_err(ScrupleError::Crypto)?;
                            self.signatures.push(PartialSig {
                                addr_hash_hex: addr_hex.clone(),
                                pubkey_hex: pk_hex,
                                sig_hex: hex::encode(sig),
                            });
                            added += 1;
                        }
                    }
                }
            }
        }
        Ok(added)
    }

    /// Merge valid SQIsign signatures from another `PartialTx` for the exact same unsigned tx.
    pub fn merge_signatures(&mut self, other: &PartialTx) -> ScrupleResult<usize> {
        let sighash = self.sighash()?;
        if sighash != other.sighash()? || self.txid() != other.txid() {
            return Err(ScrupleError::InvalidArgument(
                "cannot merge signatures from a different PartialTx".into(),
            ));
        }
        let mut required_v1: BTreeSet<Hash32> = BTreeSet::new();
        let mut required_v2: BTreeSet<Hash32> = BTreeSet::new();
        for inp in &self.spent_inputs {
            if inp.utxo.output.addr_version == ADDR_VERSION_SQISIGN_L1 {
                required_v1.insert(inp.utxo.output.addr_hash);
            } else if inp.utxo.output.addr_version == ADDR_VERSION_MULTISIG_SQISIGN_L1 {
                required_v2.insert(inp.utxo.output.addr_hash);
            }
        }
        let mut desc_map: BTreeMap<Hash32, MultisigDescriptor> = BTreeMap::new();
        for d in &self.multisig_descriptors {
            d.validate()?;
            desc_map.insert(d.addr_hash()?, d.clone());
        }

        let mut added = 0usize;
        for ps in &other.signatures {
            let Some((ah, pk, sig)) = decode_partial_sig(ps) else {
                continue;
            };
            let is_expected_signer = (required_v1.contains(&ah)
                && address_hash_from_pubkey(&pk) == ah)
                || (required_v2.contains(&ah)
                    && desc_map
                        .get(&ah)
                        .is_some_and(|d| d.pubkeys.binary_search(&pk).is_ok()));
            if !is_expected_signer {
                continue;
            }
            if verify_signature(&pk, &sighash, &sig).is_err() {
                continue;
            }
            if has_valid_partial_sig(&self.signatures, &ah, &pk, &sighash) {
                continue;
            }
            let addr_hex = hex::encode(ah);
            let pk_hex = hex::encode(pk);
            self.prune_extraneous_partial_sigs();
            self.signatures.retain(|s| {
                !(s.addr_hash_hex.trim().eq_ignore_ascii_case(&addr_hex)
                    && s.pubkey_hex.trim().eq_ignore_ascii_case(&pk_hex))
            });
            self.signatures.push(ps.clone());
            added += 1;
        }
        Ok(added)
    }

    /// Verify collected SQIsign signatures against `sighash` and build a canonical
    /// ready-to-broadcast [`Transaction`] with strictly sorted `TxAuth::Multisig` / `SingleSig`.
    pub fn finalize(&self) -> ScrupleResult<Transaction> {
        let sighash = self.sighash()?;

        let mut required_addrs: BTreeSet<(u8, Hash32)> = BTreeSet::new();
        for inp in &self.spent_inputs {
            required_addrs.insert((inp.utxo.output.addr_version, inp.utxo.output.addr_hash));
        }
        let mut desc_map: BTreeMap<Hash32, MultisigDescriptor> = BTreeMap::new();
        for desc in &self.multisig_descriptors {
            desc.validate()?;
            desc_map.insert(desc.addr_hash()?, desc.clone());
        }

        let parsed_sigs: Vec<(Hash32, [u8; PK_LEN], [u8; SIG_LEN])> = self
            .signatures
            .iter()
            .filter_map(decode_partial_sig)
            .collect();

        let mut auth: Vec<TxAuth> = Vec::with_capacity(required_addrs.len());
        for (ver, addr_hash) in required_addrs {
            if ver == ADDR_VERSION_SQISIGN_L1 {
                let mut found: Option<([u8; PK_LEN], [u8; SIG_LEN])> = None;
                for &(ah, pk, sig) in &parsed_sigs {
                    if ah == addr_hash
                        && address_hash_from_pubkey(&pk) == addr_hash
                        && verify_signature(&pk, &sighash, &sig).is_ok()
                    {
                        found = Some((pk, sig));
                        break;
                    }
                }
                let (pk, sig) = found.ok_or_else(|| {
                    ScrupleError::InvalidArgument(format!(
                        "missing valid signature for v1 address {}",
                        hex::encode(addr_hash)
                    ))
                })?;
                auth.push(TxAuth::SingleSig { pubkey: pk, sig });
            } else {
                let desc = desc_map.get(&addr_hash).ok_or_else(|| {
                    ScrupleError::InvalidArgument(format!(
                        "missing multisig descriptor for hash {}",
                        hex::encode(addr_hash)
                    ))
                })?;
                let mut valid_by_idx: BTreeMap<u8, [u8; SIG_LEN]> = BTreeMap::new();
                for &(ah, pk, sig) in &parsed_sigs {
                    if ah != addr_hash {
                        continue;
                    }
                    if let Ok(pos) = desc.pubkeys.binary_search(&pk) {
                        let idx = pos as u8;
                        if valid_by_idx.contains_key(&idx) {
                            continue;
                        }
                        if verify_signature(&pk, &sighash, &sig).is_ok() {
                            valid_by_idx.insert(idx, sig);
                        }
                    }
                }
                let need = desc.threshold as usize;
                if valid_by_idx.len() < need {
                    return Err(ScrupleError::InvalidArgument(format!(
                        "insufficient valid multisig signatures for {}: have {}, need {need}",
                        hex::encode(addr_hash),
                        valid_by_idx.len()
                    )));
                }
                let sigs: Vec<(u8, [u8; SIG_LEN])> = valid_by_idx.into_iter().take(need).collect();
                auth.push(TxAuth::Multisig {
                    threshold: desc.threshold,
                    pubkeys: desc.pubkeys.clone(),
                    sigs,
                });
            }
        }

        let tx = Transaction {
            coinbase_height: None,
            inputs: self.inputs(),
            outputs: self.outputs.clone(),
            auth,
        };
        let encoded_len = tx.to_bytes().len();
        if encoded_len > MAX_TX_SIZE {
            return Err(ScrupleError::InvalidArgument(format!(
                "finalized transaction size {encoded_len} bytes exceeds MAX_TX_SIZE ({MAX_TX_SIZE})"
            )));
        }
        Ok(tx)
    }
}

fn collect_used_descs(
    selected: &[(OutPoint, Utxo)],
    descriptors_by_hash: &BTreeMap<Hash32, MultisigDescriptor>,
) -> Vec<MultisigDescriptor> {
    let mut used: BTreeMap<Hash32, MultisigDescriptor> = BTreeMap::new();
    for (_, u) in selected {
        if let Some(d) = descriptors_by_hash.get(&u.output.addr_hash) {
            used.insert(u.output.addr_hash, d.clone());
        }
    }
    used.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multisig_xsl1z_descriptor_and_vault_backup_checksum_roundtrip_and_tamper_rejection() {
        let seed_a = [0x11u8; 64];
        let seed_b = [0x22u8; 64];
        let seed_c = [0x33u8; 64];
        let pk_a = derive_multisig_pubkey(&seed_a, 0, 0);
        let pk_b = derive_multisig_pubkey(&seed_b, 0, 0);
        let pk_c = derive_multisig_pubkey(&seed_c, 0, 0);

        let vault = MultisigVault::new(
            "Family Cold Vault".into(),
            2,
            vec![
                ("Phone".into(), CosignerRole::Phone, pk_b),
                ("Desktop".into(), CosignerRole::Desktop, pk_a),
                ("Paper".into(), CosignerRole::OfflineBackup, pk_c),
            ],
            1_796_500_000,
        )
        .unwrap();

        let addr = vault.address_bech32m(Network::Mainnet).unwrap();
        assert!(addr.starts_with("xsl1z"), "v2 multisig must start with xsl1z, got {addr}");
        let sec_code = vault.security_code(Network::Mainnet).unwrap();
        assert_eq!(sec_code.len(), 9);
        assert_eq!(sec_code.as_bytes()[4], b'-');

        let backup = VaultBackupConfig::from_vault(Network::Mainnet, &vault).unwrap();
        assert_eq!(backup.format, VAULT_BACKUP_FORMAT_V1);
        let json = backup.to_json_pretty().unwrap();
        let recovered = VaultBackupConfig::from_json(&json)
            .unwrap()
            .into_validated_vault(Network::Mainnet)
            .unwrap();
        assert_eq!(recovered, vault);

        // Tampering with checksum or network MUST fail closed!
        let mut tampered = backup.clone();
        tampered.checksum_hex = "00".repeat(32);
        assert!(tampered.into_validated_vault(Network::Mainnet).is_err());
        assert!(backup.into_validated_vault(Network::Testnet).is_err());
    }

    #[test]
    fn partial_tx_inspect_never_trusts_untrusted_descriptors_for_change_classification() {
        let seed_a = [0x11u8; 64];
        let seed_b = [0x22u8; 64];
        let seed_attacker = [0x99u8; 64];
        let pk_a = derive_multisig_pubkey(&seed_a, 0, 0);
        let pk_b = derive_multisig_pubkey(&seed_b, 0, 0);
        let pk_att = derive_multisig_pubkey(&seed_attacker, 0, 0);

        let honest_desc = MultisigDescriptor::new(2, vec![pk_a, pk_b]).unwrap();
        let honest_hash = honest_desc.addr_hash().unwrap();
        // Attacker crafts a 1-of-1 sole-custody xsl2 descriptor and bundles a dust input from it
        // so `partial.multisig_descriptors` legitimately contains the attacker's descriptor!
        let attacker_desc = MultisigDescriptor::new(1, vec![pk_att]).unwrap();
        let attacker_hash = attacker_desc.addr_hash().unwrap();

        let partial = PartialTx::new_custom(
            &[
                (
                    OutPoint { height: 100, tx_index: 1, out_index: 0 },
                    Utxo {
                        txid: [0xaa; 32],
                        output: Output {
                            addr_version: ADDR_VERSION_MULTISIG_SQISIGN_L1,
                            addr_hash: honest_hash,
                            amount: 10_000_000,
                        },
                        is_coinbase: false,
                    },
                ),
                (
                    OutPoint { height: 101, tx_index: 1, out_index: 0 },
                    Utxo {
                        txid: [0xbb; 32],
                        output: Output {
                            addr_version: ADDR_VERSION_MULTISIG_SQISIGN_L1,
                            addr_hash: attacker_hash,
                            amount: 5_000,
                        },
                        is_coinbase: false,
                    },
                ),
            ],
            vec![Output {
                addr_version: ADDR_VERSION_MULTISIG_SQISIGN_L1,
                addr_hash: attacker_hash,
                amount: 9_990_000,
            }],
            vec![honest_desc, attacker_desc],
        )
        .unwrap();

        // Caller ONLY trusts `honest_hash`, NOT `attacker_hash`!
        let trusted: BTreeSet<Hash32> = [honest_hash].into_iter().collect();
        let inspection = partial.inspect(Network::Mainnet, &trusted).unwrap();
        assert_eq!(inspection.outputs.len(), 1);
        assert!(
            !inspection.outputs[0].is_vault_change,
            "attacker's sole-custody descriptor in PartialTx MUST NEVER be classified as [vault change]!"
        );
    }

    #[test]
    fn partial_tx_propose_sign_merge_finalize_2of3_multisig_consensus_valid() {
        let seed_a = [0x11u8; 64];
        let seed_b = [0x22u8; 64];
        let seed_c = [0x33u8; 64];
        let pk_a = derive_multisig_pubkey(&seed_a, 0, 0);
        let pk_b = derive_multisig_pubkey(&seed_b, 0, 0);
        let pk_c = derive_multisig_pubkey(&seed_c, 0, 0);

        let vault = MultisigVault::new(
            "2-of-3 Treasury".into(),
            2,
            vec![
                ("A".into(), CosignerRole::Desktop, pk_a),
                ("B".into(), CosignerRole::Phone, pk_b),
                ("C".into(), CosignerRole::OfflineBackup, pk_c),
            ],
            1_796_500_000,
        )
        .unwrap();
        let desc = vault.descriptor().unwrap();
        let ms_hash = desc.addr_hash().unwrap();
        let mut descs = BTreeMap::new();
        descs.insert(ms_hash, desc);

        let utxo = Utxo {
            txid: [0x55; 32],
            output: Output {
                addr_version: ADDR_VERSION_MULTISIG_SQISIGN_L1,
                addr_hash: ms_hash,
                amount: 5_000_000,
            },
            is_coinbase: false,
        };
        let spendable = vec![(
            OutPoint {
                height: 500,
                tx_index: 2,
                out_index: 0,
            },
            utxo.clone(),
        )];

        let recipient_hash = [0x77; 32];
        let proposed = PartialTx::propose_for_vault(
            &descs,
            ms_hash,
            &spendable,
            ADDR_VERSION_SQISIGN_L1,
            recipient_hash,
            1_000_000,
            MIN_RELAY_FEE_PER_BYTE,
        )
        .unwrap();

        let trusted = vault.all_addr_hashes().unwrap();
        let insp0 = proposed.inspect(Network::Mainnet, &trusted).unwrap();
        assert!(!insp0.is_ready_to_finalize);
        assert_eq!(insp0.outputs.len(), 2);
        assert!(insp0.outputs.iter().any(|o| o.is_vault_change));
        assert!(insp0.outputs.iter().any(|o| !o.is_vault_change && o.amount_grains == 1_000_000));

        // Cosigner A and Cosigner C sign independently in parallel, then merge!
        let mut copy_a = proposed.clone();
        assert_eq!(
            copy_a
                .sign_with_seed(&seed_a, Network::Mainnet, std::slice::from_ref(&vault), &[])
                .unwrap(),
            1
        );
        // 1-of-2 cannot finalize yet.
        assert!(copy_a.finalize().is_err());

        let mut copy_c = proposed.clone();
        assert_eq!(
            copy_c
                .sign_with_seed(&seed_c, Network::Mainnet, std::slice::from_ref(&vault), &[])
                .unwrap(),
            1
        );

        assert_eq!(copy_a.merge_signatures(&copy_c).unwrap(), 1);
        let insp_ready = copy_a.inspect(Network::Mainnet, &trusted).unwrap();
        assert!(insp_ready.is_ready_to_finalize);

        let finalized = copy_a.finalize().unwrap();
        finalized
            .verify_consensus_signatures(&[utxo])
            .expect("finalized 2-of-3 multisig transaction must pass full consensus SQIsign verification!");
    }

    #[test]
    fn partial_tx_enforces_size_and_signature_caps() {
        let oversized = " ".repeat(MAX_PARTIAL_TX_FILE_BYTES + 1);
        assert!(PartialTx::from_json(&oversized).is_err());

        let seed_a = [0x11u8; 64];
        let pk_a = derive_multisig_pubkey(&seed_a, 0, 0);
        let desc = MultisigDescriptor::new(1, vec![pk_a]).unwrap();
        let ms_hash = desc.addr_hash().unwrap();
        let mut p = PartialTx::new_custom(
            &[(
                OutPoint { height: 1, tx_index: 0, out_index: 0 },
                Utxo {
                    txid: [0x11; 32],
                    output: Output {
                        addr_version: ADDR_VERSION_MULTISIG_SQISIGN_L1,
                        addr_hash: ms_hash,
                        amount: 100_000,
                    },
                    is_coinbase: false,
                },
            )],
            vec![Output {
                addr_version: ADDR_VERSION_SQISIGN_L1,
                addr_hash: [0x22; 32],
                amount: 90_000,
            }],
            vec![desc],
        )
        .unwrap();

        // Exceeding `required_signer_slots` (1) MUST be rejected by `validate()`.
        p.signatures.push(PartialSig {
            addr_hash_hex: hex::encode(ms_hash),
            pubkey_hex: hex::encode(pk_a),
            sig_hex: "00".repeat(SIG_LEN),
        });
        p.signatures.push(PartialSig {
            addr_hash_hex: hex::encode(ms_hash),
            pubkey_hex: "ff".repeat(PK_LEN),
            sig_hex: "00".repeat(SIG_LEN),
        });
        assert!(p.validate().is_err());
    }

    #[test]
    fn rotating_vault_index_advancement_and_odd_pool_bounds() {
        let seed_a = [0x11u8; 64];
        let seed_b = [0x22u8; 64];
        let a0 = derive_multisig_pubkey(&seed_a, 0, 0);
        let a1 = derive_multisig_pubkey(&seed_a, 0, 1);
        let b0 = derive_multisig_pubkey(&seed_b, 0, 0);
        let b1 = derive_multisig_pubkey(&seed_b, 0, 1);
        let b2 = derive_multisig_pubkey(&seed_b, 0, 2);
        let pool_a = vec![a0, a1, a0, a1, a0, a1];
        let pool_b = vec![b0, b0, b1, b1, b2, b2];

        // Pool size 6: valid evens = {0, 2, 4}, valid odds = {1, 3, 5}.
        let mut vault = MultisigVault::new_with_pools(
            "Rotating 6".into(),
            2,
            0,
            vec![
                ("A".into(), CosignerRole::Desktop, pool_a.clone(), None),
                ("B".into(), CosignerRole::Phone, pool_b.clone(), None),
            ],
            1_750_000_000,
        )
        .unwrap();
        assert_eq!(vault.max_receive_index(), 4);
        assert_eq!(vault.max_change_index(), 5);
        assert_eq!(vault.current_receive_index(), 0);
        assert_eq!(vault.current_change_index(), 1);

        let used: BTreeSet<u32> = [0, 1, 2].into_iter().collect();
        assert!(vault.advance_indices_past_used(&used));
        assert_eq!(vault.next_receive_index, 4);
        assert_eq!(vault.next_change_index, 3);

        // Monotonic: stale/lower observations never regress cursors.
        let earlier: BTreeSet<u32> = [0, 1].into_iter().collect();
        assert!(!vault.advance_indices_past_used(&earlier));
        assert_eq!(vault.next_receive_index, 4);
        assert_eq!(vault.next_change_index, 3);

        // Change proposal advances 3 -> 5, then clamps safely at 5 (pool exhaustion).
        assert!(vault.advance_change_index_after_use(3));
        assert_eq!(vault.next_change_index, 5);
        assert!(!vault.advance_change_index_after_use(5));
        assert_eq!(vault.next_change_index, 5);

        // Odd pool size 3: valid evens = {0, 2}, valid odd = {1} (NEVER returns even index 2!).
        let vault_odd = MultisigVault::new_with_pools(
            "Rotating 3".into(),
            2,
            0,
            vec![
                ("A".into(), CosignerRole::Desktop, pool_a[..3].to_vec(), None),
                ("B".into(), CosignerRole::Phone, pool_b[..3].to_vec(), None),
            ],
            1_750_000_000,
        )
        .unwrap();
        assert_eq!(vault_odd.max_receive_index(), 2);
        assert_eq!(vault_odd.max_change_index(), 1);
        assert_eq!(vault_odd.current_change_index(), 1);
    }
}
