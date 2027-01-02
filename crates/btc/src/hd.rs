//! Funding Key BIP-84 Native SegWit v0 (`m/84'/0'/0'/{0|1}/{i}`, `bc1q…`) HD wallet keys
//! and strict address rotation state.
//!
//! Deliberately restricts Funding Key derivation to Native SegWit v0 (P2WPKH) ONLY —
//! ZERO BIP-86 / Taproot derivation — so unspent Funding Key public keys remain hidden
//! behind HASH160 on-chain.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use bip39::Mnemonic;
use bitcoin::bip32::{ChildNumber, DerivationPath, Fingerprint, Xpriv, Xpub};
use bitcoin::secp256k1::{All, PublicKey, Secp256k1};
use bitcoin::{Address, CompressedPublicKey, Network, Script, ScriptBuf};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{BtcError, BtcResult};

/// Standard BIP-84 gap limit enforced on BOTH external (`0`) and change (`1`) chains.
pub const DEFAULT_GAP_LIMIT: u32 = 20;

/// BIP-84 external receiving chain index (`m/84'/0'/0'/0/{i}`).
pub const BIP84_EXTERNAL_CHAIN: u32 = 0;

/// BIP-84 internal change chain index (`m/84'/0'/0'/1/{j}`).
pub const BIP84_CHANGE_CHAIN: u32 = 1;

static SECP: LazyLock<Secp256k1<All>> = LazyLock::new(Secp256k1::new);

pub(crate) fn secp_context() -> &'static Secp256k1<All> {
    &SECP
}

/// BIP-84 account chain branch (`0` = external receive, `1` = internal change).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bip84Chain {
    External,
    Change,
}

impl Bip84Chain {
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::External => BIP84_EXTERNAL_CHAIN,
            Self::Change => BIP84_CHANGE_CHAIN,
        }
    }

    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::External),
            1 => Some(Self::Change),
            _ => None,
        }
    }
}

/// Derived BIP-84 Native SegWit v0 (`bc1q…`) address metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedBip84Address {
    pub chain: Bip84Chain,
    pub index: u32,
    pub address: String,
    pub script_pubkey_hex: String,
    /// 33-byte compressed secp256k1 public key hex.
    pub pubkey_hex: String,
}

/// Persistent BIP-84 address rotation & reuse tracking state.
///
/// Tracks `next_receive_index`, `next_change_index`, and `(chain, index)` pairs that have
/// received or spent outputs so spent Funding Key addresses are flagged if reuse is attempted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bip84AddressBookState {
    pub next_receive_index: u32,
    pub next_change_index: u32,
    #[serde(default)]
    pub spent_address_indices: BTreeSet<(u32, u32)>,
    #[serde(default)]
    pub used_address_indices: BTreeSet<(u32, u32)>,
}

impl Bip84AddressBookState {
    /// Record that an address at `(chain, index)` has appeared in transaction history.
    pub fn mark_used(&mut self, chain: Bip84Chain, index: u32) {
        self.used_address_indices.insert((chain.as_u32(), index));
        match chain {
            Bip84Chain::External => {
                if index.saturating_add(1) > self.next_receive_index {
                    self.next_receive_index = index.saturating_add(1);
                }
            }
            Bip84Chain::Change => {
                if index.saturating_add(1) > self.next_change_index {
                    self.next_change_index = index.saturating_add(1);
                }
            }
        }
    }

    /// Record that an output at `(chain, index)` has been spent (revealing its public key on-chain).
    pub fn mark_spent(&mut self, chain: Bip84Chain, index: u32) {
        self.spent_address_indices.insert((chain.as_u32(), index));
        self.mark_used(chain, index);
    }

    /// Returns `true` if the Funding Key address at `(chain, index)` was previously spent.
    pub fn is_spent(&self, chain: Bip84Chain, index: u32) -> bool {
        self.spent_address_indices.contains(&(chain.as_u32(), index))
    }

    /// Returns `true` if the address has ever appeared on-chain (received or spent).
    pub fn is_used(&self, chain: Bip84Chain, index: u32) -> bool {
        self.used_address_indices.contains(&(chain.as_u32(), index))
            || self.is_spent(chain, index)
    }

    /// Flag address reuse clearly so the UI can warn before reusing a spent or used address.
    pub fn check_reuse_warning(&self, chain: Bip84Chain, index: u32) -> Option<&'static str> {
        if self.is_spent(chain, index) {
            Some(
                "This Funding Key address has already been spent (its public key is revealed on-chain). Rotate to a fresh bc1q address.",
            )
        } else if self.is_used(chain, index) {
            Some(
                "This Funding Key address has already received funds. Use a fresh bc1q address for privacy.",
            )
        } else {
            None
        }
    }

    /// Peek the current fresh receive index (skipping any spent or used indices).
    pub fn peek_fresh_receive_index(&self) -> u32 {
        let mut idx = self.next_receive_index;
        while self.is_used(Bip84Chain::External, idx) {
            idx = idx.saturating_add(1);
        }
        idx
    }

    /// Allocate a fresh receive index and advance `next_receive_index` strictly monotonically.
    pub fn allocate_next_receive(&mut self) -> u32 {
        let idx = self.peek_fresh_receive_index();
        self.next_receive_index = idx.saturating_add(1);
        idx
    }

    /// Peek the current fresh change index (skipping any spent or used indices).
    pub fn peek_fresh_change_index(&self) -> u32 {
        let mut idx = self.next_change_index;
        while self.is_used(Bip84Chain::Change, idx) {
            idx = idx.saturating_add(1);
        }
        idx
    }

    /// Allocate a fresh change index and advance `next_change_index` strictly monotonically.
    pub fn allocate_next_change(&mut self) -> u32 {
        let idx = self.peek_fresh_change_index();
        self.next_change_index = idx.saturating_add(1);
        idx
    }
}

/// Self-custodial BIP-84 Native SegWit v0 (`m/84'/0'/0'`) wallet key material rooted in
/// `nostr.blue`'s Unified BIP-39 Funding Key.
///
/// Redacts all secret key material in `Debug` output and wraps seeds/xprvs in [`Zeroizing`].
pub struct Bip84WalletKeys {
    master_seed: Zeroizing<[u8; 64]>,
    master_fingerprint: [u8; 4],
    account_xpub: Xpub,
    external_xpub: Xpub,
    change_xpub: Xpub,
    account_xpriv_bytes: Zeroizing<[u8; 78]>,
}

impl std::fmt::Debug for Bip84WalletKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bip84WalletKeys")
            .field("master_fingerprint", &self.master_fingerprint_hex())
            .field("account_xpub", &self.account_xpub.to_string())
            .field("account_xpriv", &"[REDACTED]")
            .finish()
    }
}

fn bip84_account_path() -> DerivationPath {
    DerivationPath::from(vec![
        ChildNumber::from_hardened_idx(84).expect("valid hardened 84"),
        ChildNumber::from_hardened_idx(0).expect("valid hardened 0"),
        ChildNumber::from_hardened_idx(0).expect("valid hardened 0"),
    ])
}

impl Bip84WalletKeys {
    /// Parse a BIP-39 mnemonic (12 or 24 words, empty passphrase) and derive BIP-84 account keys.
    pub fn from_mnemonic(mnemonic_phrase: &str) -> BtcResult<Self> {
        let parsed = Mnemonic::parse_normalized(mnemonic_phrase.trim())
            .map_err(|e| BtcError::InvalidMnemonic(e.to_string()))?;
        let seed = Zeroizing::new(parsed.to_seed_normalized(""));
        Self::from_seed(&seed)
    }

    /// Derive BIP-84 account keys (`m/84'/0'/0'`) from a 64-byte BIP-39 master seed.
    pub fn from_seed(master_seed: &[u8; 64]) -> BtcResult<Self> {
        let secp = secp_context();
        let mut root = Xpriv::new_master(Network::Bitcoin, master_seed)
            .map_err(|e| BtcError::Crypto(format!("BIP-32 master key derivation failed: {e}")))?;
        let fp = root.fingerprint(secp).to_bytes();
        let account_res = root.derive_priv(secp, &bip84_account_path());
        root.private_key.non_secure_erase();

        let mut account_xpriv = account_res
            .map_err(|e| BtcError::Crypto(format!("BIP-84 account derivation failed: {e}")))?;
        let account_xpub = Xpub::from_priv(secp, &account_xpriv);
        let account_xpriv_bytes = Zeroizing::new(account_xpriv.encode());
        account_xpriv.private_key.non_secure_erase();

        let external_xpub = account_xpub
            .ckd_pub(
                secp,
                ChildNumber::from_normal_idx(BIP84_EXTERNAL_CHAIN).expect("valid chain 0"),
            )
            .map_err(|e| BtcError::Crypto(format!("BIP-84 external chain failed: {e}")))?;
        let change_xpub = account_xpub
            .ckd_pub(
                secp,
                ChildNumber::from_normal_idx(BIP84_CHANGE_CHAIN).expect("valid chain 1"),
            )
            .map_err(|e| BtcError::Crypto(format!("BIP-84 change chain failed: {e}")))?;

        Ok(Self {
            master_seed: Zeroizing::new(*master_seed),
            master_fingerprint: fp,
            account_xpub,
            external_xpub,
            change_xpub,
            account_xpriv_bytes,
        })
    }

    /// 64-byte BIP-39 master seed (used for vault AEAD key derivation).
    pub fn master_seed(&self) -> &[u8; 64] {
        &self.master_seed
    }

    /// 4-byte BIP-32 master key fingerprint.
    pub fn master_fingerprint(&self) -> [u8; 4] {
        self.master_fingerprint
    }

    /// `bitcoin::bip32::Fingerprint` wrapper for PSBT metadata.
    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::from(self.master_fingerprint)
    }

    /// Lowercase 8-char hex master fingerprint.
    pub fn master_fingerprint_hex(&self) -> String {
        hex::encode(self.master_fingerprint)
    }

    /// Watch-only account extended public key (`xpub…` at `m/84'/0'/0'`).
    pub fn account_xpub(&self) -> String {
        self.account_xpub.to_string()
    }

    /// Full BIP-84 derivation path `m/84'/0'/0'/{chain}/{index}`.
    pub fn derivation_path(chain: Bip84Chain, index: u32) -> BtcResult<DerivationPath> {
        let idx = ChildNumber::from_normal_idx(index)
            .map_err(|e| BtcError::InvalidArgument(format!("invalid BIP-84 index {index}: {e}")))?;
        Ok(DerivationPath::from(vec![
            ChildNumber::from_hardened_idx(84).expect("84'"),
            ChildNumber::from_hardened_idx(0).expect("0'"),
            ChildNumber::from_hardened_idx(0).expect("0'"),
            ChildNumber::from_normal_idx(chain.as_u32()).expect("chain"),
            idx,
        ]))
    }

    /// Parse a BIP-32 derivation path and accept ONLY strict `m/84'/0'/0'/{0|1}/{index}` paths.
    pub fn parse_bip84_path(path: &DerivationPath) -> Option<(Bip84Chain, u32)> {
        let parts: &[ChildNumber] = path.as_ref();
        if parts.len() != 5 {
            return None;
        }
        if parts[0] != (ChildNumber::Hardened { index: 84 })
            || parts[1] != (ChildNumber::Hardened { index: 0 })
            || parts[2] != (ChildNumber::Hardened { index: 0 })
        {
            return None;
        }
        let chain = match parts[3] {
            ChildNumber::Normal { index } => Bip84Chain::from_u32(index)?,
            ChildNumber::Hardened { .. } => return None,
        };
        let idx = match parts[4] {
            ChildNumber::Normal { index } => index,
            ChildNumber::Hardened { .. } => return None,
        };
        Some((chain, idx))
    }

    /// Derive the compressed public key at `m/84'/0'/0'/{chain}/{index}`.
    pub fn derive_pubkey(&self, chain: Bip84Chain, index: u32) -> BtcResult<PublicKey> {
        let secp = secp_context();
        let branch = match chain {
            Bip84Chain::External => &self.external_xpub,
            Bip84Chain::Change => &self.change_xpub,
        };
        let idx = ChildNumber::from_normal_idx(index)
            .map_err(|e| BtcError::InvalidArgument(format!("invalid BIP-84 index {index}: {e}")))?;
        let child = branch
            .ckd_pub(secp, idx)
            .map_err(|e| BtcError::Crypto(format!("BIP-84 pubkey derivation failed: {e}")))?;
        Ok(child.public_key)
    }

    /// Derive a Native SegWit v0 P2WPKH (`bc1q…`) address at `m/84'/0'/0'/{chain}/{index}`.
    pub fn derive_address(&self, chain: Bip84Chain, index: u32) -> BtcResult<DerivedBip84Address> {
        let pk = self.derive_pubkey(chain, index)?;
        let cpk = CompressedPublicKey(pk);
        let addr = Address::p2wpkh(&cpk, Network::Bitcoin);
        let spk = addr.script_pubkey();
        Ok(DerivedBip84Address {
            chain,
            index,
            address: addr.to_string(),
            script_pubkey_hex: hex::encode(spk.as_bytes()),
            pubkey_hex: hex::encode(pk.serialize()),
        })
    }

    /// Derive a `ScriptBuf` for P2WPKH at `m/84'/0'/0'/{chain}/{index}`.
    pub fn derive_script_pubkey(&self, chain: Bip84Chain, index: u32) -> BtcResult<ScriptBuf> {
        let pk = self.derive_pubkey(chain, index)?;
        let cpk = CompressedPublicKey(pk);
        Ok(Address::p2wpkh(&cpk, Network::Bitcoin).script_pubkey())
    }

    /// Batch-derive `count` sequential P2WPKH addresses on `chain` starting at `start_index`.
    pub fn derive_range(
        &self,
        chain: Bip84Chain,
        start_index: u32,
        count: u32,
    ) -> BtcResult<Vec<DerivedBip84Address>> {
        let mut out = Vec::with_capacity(count as usize);
        for offset in 0..count {
            let idx = start_index
                .checked_add(offset)
                .ok_or_else(|| BtcError::InvalidArgument("BIP-84 index overflow".into()))?;
            out.push(self.derive_address(chain, idx)?);
        }
        Ok(out)
    }

    /// Derive a transient zeroized 32-byte private key + compressed public key at
    /// `m/84'/0'/0'/{chain}/{index}` for signing or BIP-352 ECDH.
    pub fn derive_signing_key(
        &self,
        chain: Bip84Chain,
        index: u32,
    ) -> BtcResult<(Zeroizing<[u8; 32]>, PublicKey)> {
        let secp = secp_context();
        let idx = ChildNumber::from_normal_idx(index)
            .map_err(|e| BtcError::InvalidArgument(format!("invalid BIP-84 index {index}: {e}")))?;
        let branch = ChildNumber::from_normal_idx(chain.as_u32()).expect("valid chain");
        let path = [branch, idx];
        let mut account_xpriv = Xpriv::decode(self.account_xpriv_bytes.as_slice())
            .map_err(|e| BtcError::Crypto(format!("BIP-32 account xpriv decode failed: {e}")))?;
        let child_res = account_xpriv.derive_priv(secp, &path);
        account_xpriv.private_key.non_secure_erase();
        let mut child = child_res
            .map_err(|e| BtcError::Crypto(format!("BIP-84 signing key derivation failed: {e}")))?;
        let secret = Zeroizing::new(child.private_key.secret_bytes());
        let pubkey = PublicKey::from_secret_key(secp, &child.private_key);
        child.private_key.non_secure_erase();
        Ok((secret, pubkey))
    }

    /// Re-derive the P2WPKH script at `m/84'/0'/0'/{chain}/{index}` and check exact equality.
    pub fn verify_p2wpkh_script(
        &self,
        chain: Bip84Chain,
        index: u32,
        script: &Script,
    ) -> BtcResult<bool> {
        let expected = self.derive_script_pubkey(chain, index)?;
        Ok(expected.as_script() == script)
    }

    /// Search local BIP-84 external `[0..max_external)` and change `[0..max_change)` windows
    /// for a matching P2WPKH `scriptPubKey`.
    pub fn find_local_script(
        &self,
        script: &Script,
        max_external: u32,
        max_change: u32,
    ) -> Option<(Bip84Chain, u32)> {
        if !script.is_p2wpkh() {
            return None;
        }
        for idx in 0..max_change {
            if self
                .verify_p2wpkh_script(Bip84Chain::Change, idx, script)
                .unwrap_or(false)
            {
                return Some((Bip84Chain::Change, idx));
            }
        }
        for idx in 0..max_external {
            if self
                .verify_p2wpkh_script(Bip84Chain::External, idx, script)
                .unwrap_or(false)
            {
                return Some((Bip84Chain::External, idx));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OFFICIAL_BIP84_MNEMONIC: &str =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn bip84_official_spec_vectors_match_exactly() {
        let keys = Bip84WalletKeys::from_mnemonic(OFFICIAL_BIP84_MNEMONIC).unwrap();
        assert_eq!(keys.master_fingerprint_hex(), "73c5da0a");
        assert!(keys.account_xpub().starts_with("xpub"));

        let ext0 = keys.derive_address(Bip84Chain::External, 0).unwrap();
        let ext1 = keys.derive_address(Bip84Chain::External, 1).unwrap();
        let chg0 = keys.derive_address(Bip84Chain::Change, 0).unwrap();

        assert_eq!(ext0.address, "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu");
        assert_eq!(ext1.address, "bc1qnjg0jd8228aq7egyzacy8cys3knf9xvrerkf9g");
        assert_eq!(chg0.address, "bc1q8c6fshw2dlwun7ekn9qwf37cu2rn755upcp6el");

        // Signing key pubkey matches address pubkey
        let (sk, pk) = keys.derive_signing_key(Bip84Chain::External, 0).unwrap();
        assert_eq!(hex::encode(pk.serialize()), ext0.pubkey_hex);
        assert_eq!(sk.len(), 32);

        // Debug redacts xprv
        let dbg = format!("{keys:?}");
        assert!(dbg.contains("[REDACTED]"));
        assert!(!dbg.contains("xprv"));
    }

    #[test]
    fn address_rotation_tracks_spent_and_flags_reuse() {
        let mut book = Bip84AddressBookState::default();
        assert_eq!(book.peek_fresh_receive_index(), 0);
        assert_eq!(book.check_reuse_warning(Bip84Chain::External, 0), None);

        book.mark_used(Bip84Chain::External, 0);
        assert!(book.check_reuse_warning(Bip84Chain::External, 0).is_some());
        assert_eq!(book.peek_fresh_receive_index(), 1);

        book.mark_spent(Bip84Chain::External, 0);
        assert!(book.is_spent(Bip84Chain::External, 0));
        let warn = book.check_reuse_warning(Bip84Chain::External, 0).unwrap();
        assert!(warn.contains("already been spent"));

        let next = book.allocate_next_receive();
        assert_eq!(next, 1);
        assert_eq!(book.next_receive_index, 2);
    }
}
