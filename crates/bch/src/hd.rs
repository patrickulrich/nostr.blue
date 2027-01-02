//! BIP-32 / BIP-44 Bitcoin Cash HD key derivation (`m/44'/145'/0'/{0|1}/{i}`) and WIF decoding.
//!
//! Uses `bitcoin 0.32` internally as a single coherent secp256k1/BIP-32/WIF crypto stack
//! without leaking `bitcoin` types across `nostrblue-bch`'s public API.

use std::sync::LazyLock;

use bip39::Mnemonic;
use bitcoin::bip32::{ChildNumber, DerivationPath, Xpriv, Xpub};
use bitcoin::hashes::{hash160, Hash};
use bitcoin::secp256k1::{All, PublicKey, Secp256k1, SecretKey};
use bitcoin::{Network, PrivateKey};
use nostrblue_protocol::bch_tips::{electrum_scripthash_from_script, encode_cashaddr_p2pkh};
pub use nostrblue_protocol::bch_types::{
    BchChain, BchDerivationScheme, BchNetwork, DerivedBchAddress, HD_GAP_LIMIT,
};
use zeroize::Zeroizing;

use crate::error::{BchError, BchResult};

/// Process-wide cached `Secp256k1<All>` context avoiding per-derivation / per-signing
/// table re-allocation across HD gap scans, sweeps, and transaction signing.
static SECP: LazyLock<Secp256k1<All>> = LazyLock::new(Secp256k1::new);

pub(crate) fn secp_context() -> &'static Secp256k1<All> {
    &SECP
}

pub(crate) const fn bitcoin_network(network: BchNetwork) -> Network {
    match network {
        BchNetwork::Mainnet => Network::Bitcoin,
        BchNetwork::Chipnet => Network::Testnet,
    }
}

/// Decoded mainnet/chipnet WIF private key preserving compression flag for exact P2PKH derivation.
///
/// Implements a redacted [`std::fmt::Debug`] so `secret_key` bytes are never printed.
pub struct DecodedWif {
    pub secret_key: Zeroizing<[u8; 32]>,
    pub compressed: bool,
    pub pubkey_bytes: Vec<u8>,
    pub cashaddr: String,
    pub script_pubkey: Vec<u8>,
    pub scripthash: String,
}

impl std::fmt::Debug for DecodedWif {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodedWif")
            .field("secret_key", &"[REDACTED]")
            .field("compressed", &self.compressed)
            .field("pubkey_bytes_len", &self.pubkey_bytes.len())
            .field("cashaddr", &self.cashaddr)
            .field("scripthash", &self.scripthash)
            .finish()
    }
}

/// Cached BIP-44 account-level HD key deriver (`m/44'/{coin}'/0'`) holding pre-derived
/// External (`0`) and Change (`1`) branch [`Xpub`]s for fast O(1) public address derivation
/// plus a zeroized 78-byte serialized account [`Xpriv`] for on-demand signing key derivation.
pub struct BchAccountDeriver {
    network: BchNetwork,
    scheme: BchDerivationScheme,
    account_xpub: Xpub,
    external_xpub: Xpub,
    change_xpub: Xpub,
    account_xpriv_bytes: Zeroizing<[u8; 78]>,
}

impl std::fmt::Debug for BchAccountDeriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BchAccountDeriver")
            .field("network", &self.network)
            .field("scheme", &self.scheme)
            .field("account_xpub", &self.account_xpub.to_string())
            .field("account_xpriv", &"[REDACTED]")
            .finish()
    }
}

impl BchAccountDeriver {
    /// Derive and cache the account-level `Xpub`, External/Change branch `Xpub`s, and zeroized
    /// account `Xpriv` bytes at `m/44'/{coin}'/0'` from `master_seed`.
    pub fn from_seed(
        master_seed: &[u8; 64],
        network: BchNetwork,
        scheme: BchDerivationScheme,
    ) -> BchResult<Self> {
        let secp = secp_context();
        let mut root = Xpriv::new_master(bitcoin_network(network), master_seed)
            .map_err(|e| BchError::Crypto(format!("BIP-32 master key derivation failed: {e}")))?;
        let account_res = root.derive_priv(secp, &account_derivation_path(scheme));
        root.private_key.non_secure_erase();
        let mut account_xpriv = account_res
            .map_err(|e| BchError::Crypto(format!("BIP-44 account derivation failed: {e}")))?;
        let account_xpub = Xpub::from_priv(secp, &account_xpriv);
        let account_xpriv_bytes = Zeroizing::new(account_xpriv.encode());
        account_xpriv.private_key.non_secure_erase();

        let external_xpub = account_xpub
            .ckd_pub(
                secp,
                ChildNumber::from_normal_idx(BchChain::External.as_u32()).expect("valid branch 0"),
            )
            .map_err(|e| BchError::Crypto(format!("BIP-44 external branch derivation failed: {e}")))?;
        let change_xpub = account_xpub
            .ckd_pub(
                secp,
                ChildNumber::from_normal_idx(BchChain::Change.as_u32()).expect("valid branch 1"),
            )
            .map_err(|e| BchError::Crypto(format!("BIP-44 change branch derivation failed: {e}")))?;

        Ok(Self {
            network,
            scheme,
            account_xpub,
            external_xpub,
            change_xpub,
            account_xpriv_bytes,
        })
    }

    /// Return the watch-only BIP-44 account extended public key (`xpub...` at `m/44'/{coin}'/0'`).
    pub fn account_xpub(&self) -> String {
        self.account_xpub.to_string()
    }

    /// Derive public CashAddr & Electrum scripthash metadata at `m/44'/{coin}'/0'/{chain}/{index}`
    /// via a single non-hardened `ckd_pub` child derivation (no root seed re-derivation).
    pub fn derive_address(&self, chain: BchChain, index: u32) -> BchResult<DerivedBchAddress> {
        let secp = secp_context();
        let branch_xpub = match chain {
            BchChain::External => &self.external_xpub,
            BchChain::Change => &self.change_xpub,
        };
        let idx = ChildNumber::from_normal_idx(index)
            .map_err(|e| BchError::InvalidArgument(format!("invalid BIP-44 index {index}: {e}")))?;
        let child = branch_xpub
            .ckd_pub(secp, idx)
            .map_err(|e| BchError::Crypto(format!("BIP-44 address derivation failed: {e}")))?;
        let compressed = child.public_key.serialize();
        let hash20: [u8; 20] = *hash160::Hash::hash(&compressed).as_byte_array();
        let cashaddr = encode_cashaddr_p2pkh(self.network.cashaddr_network(), &hash20);
        let script = p2pkh_script_pubkey(&hash20);
        let scripthash = electrum_scripthash_from_script(&script);

        Ok(DerivedBchAddress {
            chain,
            index,
            cashaddr,
            script_pubkey_hex: hex::encode(script),
            scripthash,
            pubkey_hash_hex: hex::encode(hash20),
        })
    }

    /// Batch-derive `count` sequential public addresses starting at `start_index` on `chain`
    /// using the cached branch `Xpub`.
    pub fn derive_range(
        &self,
        chain: BchChain,
        start_index: u32,
        count: u32,
    ) -> BchResult<Vec<DerivedBchAddress>> {
        let mut out = Vec::with_capacity(count as usize);
        for offset in 0..count {
            let idx = start_index.checked_add(offset).ok_or_else(|| {
                BchError::InvalidArgument("BIP-44 address index overflow".into())
            })?;
            out.push(self.derive_address(chain, idx)?);
        }
        Ok(out)
    }

    /// Derive a transient zeroized 32-byte private key + 33-byte compressed public key at
    /// `m/44'/{coin}'/0'/{chain}/{index}` directly from the cached account `Xpriv`.
    pub fn derive_signing_key(
        &self,
        chain: BchChain,
        index: u32,
    ) -> BchResult<(Zeroizing<[u8; 32]>, Vec<u8>)> {
        let secp = secp_context();
        let idx = ChildNumber::from_normal_idx(index)
            .map_err(|e| BchError::InvalidArgument(format!("invalid BIP-44 index {index}: {e}")))?;
        let branch = ChildNumber::from_normal_idx(chain.as_u32()).expect("valid branch");
        let path = [branch, idx];
        let mut account_xpriv = Xpriv::decode(self.account_xpriv_bytes.as_slice())
            .map_err(|e| BchError::Crypto(format!("BIP-32 account xpriv decode failed: {e}")))?;
        let child_res = account_xpriv.derive_priv(secp, &path);
        account_xpriv.private_key.non_secure_erase();
        let mut child = child_res
            .map_err(|e| BchError::Crypto(format!("BIP-44 signing key derivation failed: {e}")))?;
        let secret = Zeroizing::new(child.private_key.secret_bytes());
        let pubkey = PublicKey::from_secret_key(secp, &child.private_key)
            .serialize()
            .to_vec();
        child.private_key.non_secure_erase();
        Ok((secret, pubkey))
    }
}

/// Convert a valid 12-to-24-word BIP-39 mnemonic phrase into its 64-byte master seed
/// (empty passphrase per standard BIP-39 / BIP-44 coin-type 145 interoperability).
pub fn mnemonic_to_seed(mnemonic_phrase: &str) -> BchResult<Zeroizing<[u8; 64]>> {
    let parsed = Mnemonic::parse_normalized(mnemonic_phrase.trim())
        .map_err(|e| BchError::Crypto(format!("invalid BIP-39 mnemonic: {e}")))?;
    Ok(Zeroizing::new(parsed.to_seed_normalized("")))
}

fn account_derivation_path(scheme: BchDerivationScheme) -> DerivationPath {
    DerivationPath::from(vec![
        ChildNumber::from_hardened_idx(44).expect("valid hardened 44"),
        ChildNumber::from_hardened_idx(scheme.coin_type()).expect("valid hardened coin_type"),
        ChildNumber::from_hardened_idx(0).expect("valid hardened account 0"),
    ])
}

pub(crate) fn p2pkh_script_pubkey(hash20: &[u8; 20]) -> Vec<u8> {
    let mut script = Vec::with_capacity(25);
    script.push(0x76); // OP_DUP
    script.push(0xa9); // OP_HASH160
    script.push(0x14); // OP_PUSHBYTES_20
    script.extend_from_slice(hash20);
    script.push(0x88); // OP_EQUALVERIFY
    script.push(0xac); // OP_CHECKSIG
    script
}

/// Derive the watch-only BIP-44 account extended public key (`xpub...` at `m/44'/145'/0'`).
pub fn derive_account_xpub(
    master_seed: &[u8; 64],
    network: BchNetwork,
    scheme: BchDerivationScheme,
) -> BchResult<String> {
    Ok(BchAccountDeriver::from_seed(master_seed, network, scheme)?.account_xpub())
}

/// Derive public CashAddr & Electrum scripthash metadata at `m/44'/{coin}'/0'/{chain}/{index}`.
pub fn derive_bch_address(
    master_seed: &[u8; 64],
    network: BchNetwork,
    scheme: BchDerivationScheme,
    chain: BchChain,
    index: u32,
) -> BchResult<DerivedBchAddress> {
    BchAccountDeriver::from_seed(master_seed, network, scheme)?.derive_address(chain, index)
}

/// Derive a transient zeroized 32-byte private key + 33-byte compressed public key for signing.
pub fn derive_bch_signing_key(
    master_seed: &[u8; 64],
    network: BchNetwork,
    scheme: BchDerivationScheme,
    chain: BchChain,
    index: u32,
) -> BchResult<(Zeroizing<[u8; 32]>, Vec<u8>)> {
    BchAccountDeriver::from_seed(master_seed, network, scheme)?.derive_signing_key(chain, index)
}

/// Deterministically derive the first BCH receive address (`m/44'/145'/0'/0/0`) directly
/// from a BIP-39 mnemonic without initializing a Fulcrum connection.
pub fn derive_first_receive_address(
    mnemonic_phrase: &str,
    network: BchNetwork,
) -> BchResult<String> {
    let seed = mnemonic_to_seed(mnemonic_phrase)?;
    let addr = derive_bch_address(
        &seed,
        network,
        BchDerivationScheme::StandardBip44Coin145,
        BchChain::External,
        0,
    )?;
    Ok(addr.cashaddr)
}

/// Decode a compressed (`K...`/`L...`) or uncompressed (`5...`) WIF private key,
/// deriving the exact matching P2PKH CashAddr and Electrum scripthash.
pub fn decode_wif(wif: &str, network: BchNetwork) -> BchResult<DecodedWif> {
    let privkey = PrivateKey::from_wif(wif.trim())
        .map_err(|e| BchError::Crypto(format!("invalid WIF private key: {e}")))?;
    let expected_net = bitcoin_network(network);
    if privkey.network != expected_net.into() {
        return Err(BchError::InvalidAddress(format!(
            "WIF network mismatch for {:?}",
            network
        )));
    }
    let secp = secp_context();
    let mut sk = SecretKey::from_slice(&privkey.inner.secret_bytes())
        .map_err(|e| BchError::Crypto(format!("invalid secp256k1 scalar: {e}")))?;
    let pk = PublicKey::from_secret_key(secp, &sk);
    let secret_bytes = Zeroizing::new(privkey.inner.secret_bytes());
    sk.non_secure_erase();
    let pubkey_bytes = if privkey.compressed {
        pk.serialize().to_vec()
    } else {
        pk.serialize_uncompressed().to_vec()
    };
    let hash20: [u8; 20] = *hash160::Hash::hash(&pubkey_bytes).as_byte_array();
    let cashaddr = encode_cashaddr_p2pkh(network.cashaddr_network(), &hash20);
    let script_pubkey = p2pkh_script_pubkey(&hash20);
    let scripthash = electrum_scripthash_from_script(&script_pubkey);

    Ok(DecodedWif {
        secret_key: secret_bytes,
        compressed: privkey.compressed,
        pubkey_bytes,
        cashaddr,
        script_pubkey,
        scripthash,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_MNEMONIC_12: &str =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn derives_deterministic_bip44_coin145_and_xpub() {
        let seed = mnemonic_to_seed(TEST_MNEMONIC_12).unwrap();
        let addr0 = derive_bch_address(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            0,
        )
        .unwrap();
        let addr1 = derive_bch_address(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            1,
        )
        .unwrap();
        let chg0 = derive_bch_address(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::Change,
            0,
        )
        .unwrap();
        assert!(addr0.cashaddr.starts_with("bitcoincash:q"));
        assert_ne!(addr0.cashaddr, addr1.cashaddr);
        assert_ne!(addr0.cashaddr, chg0.cashaddr);
        assert_eq!(
            derive_first_receive_address(TEST_MNEMONIC_12, BchNetwork::Mainnet).unwrap(),
            addr0.cashaddr
        );
        assert_eq!(
            nostrblue_protocol::bch_types::derive_first_receive_address(
                TEST_MNEMONIC_12,
                BchNetwork::Mainnet
            )
            .unwrap(),
            addr0.cashaddr
        );

        let xpub = derive_account_xpub(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
        )
        .unwrap();
        assert!(xpub.starts_with("xpub"));

        // Coin 0 legacy scheme produces a distinct address from coin 145
        let legacy0 = derive_bch_address(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::LegacyBtcCoin0,
            BchChain::External,
            0,
        )
        .unwrap();
        assert_ne!(legacy0.cashaddr, addr0.cashaddr);
    }

    #[test]
    fn wif_compressed_vs_uncompressed_produce_distinct_cashaddrs() {
        let sk = SecretKey::from_slice(&[0x33u8; 32]).unwrap();
        let wif_c = PrivateKey::new(sk, Network::Bitcoin).to_wif();
        let wif_u = PrivateKey::new_uncompressed(sk, Network::Bitcoin).to_wif();

        let dec_c = decode_wif(&wif_c, BchNetwork::Mainnet).unwrap();
        let dec_u = decode_wif(&wif_u, BchNetwork::Mainnet).unwrap();
        assert!(dec_c.compressed);
        assert!(!dec_u.compressed);
        assert_eq!(dec_c.pubkey_bytes.len(), 33);
        assert_eq!(dec_u.pubkey_bytes.len(), 65);
        assert_ne!(dec_c.cashaddr, dec_u.cashaddr);
        assert_ne!(dec_c.scripthash, dec_u.scripthash);
    }

    #[test]
    fn cached_account_deriver_matches_full_bip32_derivation_and_redacts_debug() {
        let seed = mnemonic_to_seed(TEST_MNEMONIC_12).unwrap();
        let deriver = BchAccountDeriver::from_seed(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
        )
        .unwrap();

        // Batch range derivation via cached branch Xpub must match full Xpriv derivation bit-for-bit.
        let ext_batch = deriver.derive_range(BchChain::External, 0, 5).unwrap();
        let chg_batch = deriver.derive_range(BchChain::Change, 0, 3).unwrap();
        assert_eq!(ext_batch.len(), 5);
        assert_eq!(chg_batch.len(), 3);

        let secp = secp_context();
        let root = Xpriv::new_master(Network::Bitcoin, &seed[..]).unwrap();
        for addr in ext_batch.iter().chain(chg_batch.iter()) {
            let full_path = DerivationPath::from(vec![
                ChildNumber::from_hardened_idx(44).unwrap(),
                ChildNumber::from_hardened_idx(145).unwrap(),
                ChildNumber::from_hardened_idx(0).unwrap(),
                ChildNumber::from_normal_idx(addr.chain.as_u32()).unwrap(),
                ChildNumber::from_normal_idx(addr.index).unwrap(),
            ]);
            let child = root.derive_priv(secp, &full_path).unwrap();
            let expected_pk = PublicKey::from_secret_key(secp, &child.private_key).serialize();
            let expected_h20: [u8; 20] = *hash160::Hash::hash(&expected_pk).as_byte_array();
            assert_eq!(addr.pubkey_hash_hex, hex::encode(expected_h20));

            let (sk, pk_bytes) = deriver.derive_signing_key(addr.chain, addr.index).unwrap();
            assert_eq!(*sk, child.private_key.secret_bytes());
            assert_eq!(pk_bytes.as_slice(), expected_pk.as_slice());
        }

        // Redacted Debug must never expose private key bytes or xprv material.
        let deriver_dbg = format!("{deriver:?}");
        assert!(deriver_dbg.contains("[REDACTED]"));
        assert!(!deriver_dbg.contains("xprv"));

        let sk = SecretKey::from_slice(&[0x44u8; 32]).unwrap();
        let wif = PrivateKey::new(sk, Network::Bitcoin).to_wif();
        let dec = decode_wif(&wif, BchNetwork::Mainnet).unwrap();
        let wif_dbg = format!("{dec:?}");
        assert!(wif_dbg.contains("[REDACTED]"));
        assert!(!wif_dbg.contains("44444444"));
        assert!(!wif_dbg.contains(&wif));
    }
}
