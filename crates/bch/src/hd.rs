//! BIP-32 / BIP-44 Bitcoin Cash HD key derivation (`m/44'/145'/0'/{0|1}/{i}`) and WIF decoding.
//!
//! Uses `bitcoin 0.32` internally as a single coherent secp256k1/BIP-32/WIF crypto stack
//! without leaking `bitcoin` types across `nostrblue-bch`'s public API.

use bip39::Mnemonic;
use bitcoin::bip32::{ChildNumber, DerivationPath, Xpriv, Xpub};
use bitcoin::hashes::{hash160, Hash};
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use bitcoin::{Network, PrivateKey};
use nostrblue_protocol::bch_tips::{
    electrum_scripthash_from_script, encode_cashaddr_p2pkh, CashAddrNetwork,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::{BchError, BchResult};

/// Standard BIP-44 lookahead gap limit for HD address discovery and full rescan.
pub const HD_GAP_LIMIT: u32 = 20;

/// Bitcoin Cash network selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BchNetwork {
    #[default]
    Mainnet,
    Chipnet,
}

impl BchNetwork {
    pub const fn cashaddr_network(self) -> CashAddrNetwork {
        match self {
            Self::Mainnet => CashAddrNetwork::Mainnet,
            Self::Chipnet => CashAddrNetwork::Testnet,
        }
    }

    pub(crate) const fn bitcoin_network(self) -> Network {
        match self {
            Self::Mainnet => Network::Bitcoin,
            Self::Chipnet => Network::Testnet,
        }
    }
}

/// Derivation scheme selector.
///
/// The built-in `/bchwallet` ALWAYS derives on [`Self::StandardBip44Coin145`] (`m/44'/145'/0'`).
/// [`Self::LegacyBtcCoin0`] (`m/44'/0'/0'`) is offered strictly inside the external seed sweeper
/// for importing older wallets that derived BCH under coin type `0'`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BchDerivationScheme {
    /// Standard SLIP-44 Bitcoin Cash path: `m/44'/145'/0'/{0|1}/{index}`.
    #[default]
    StandardBip44Coin145,
    /// Legacy pre-SLIP-44 coin-0 path (external seed sweep only): `m/44'/0'/0'/{0|1}/{index}`.
    LegacyBtcCoin0,
}

impl BchDerivationScheme {
    pub const fn coin_type(self) -> u32 {
        match self {
            Self::StandardBip44Coin145 => 145,
            Self::LegacyBtcCoin0 => 0,
        }
    }
}

/// BIP-44 chain branch: external receive (`0`) or internal change (`1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BchChain {
    External = 0,
    Change = 1,
}

impl BchChain {
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::External => 0,
            Self::Change => 1,
        }
    }
}

/// Public derived BCH address metadata (zero secret key material).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedBchAddress {
    pub chain: BchChain,
    pub index: u32,
    pub cashaddr: String,
    pub script_pubkey_hex: String,
    pub scripthash: String,
    pub pubkey_hash_hex: String,
}

/// Decoded mainnet/chipnet WIF private key preserving compression flag for exact P2PKH derivation.
pub struct DecodedWif {
    pub secret_key: Zeroizing<[u8; 32]>,
    pub compressed: bool,
    pub pubkey_bytes: Vec<u8>,
    pub cashaddr: String,
    pub script_pubkey: Vec<u8>,
    pub scripthash: String,
}

/// Convert a valid 12-to-24-word BIP-39 mnemonic phrase into its 64-byte master seed
/// (empty passphrase, matching Electron Cash / Selene / Paytaca / Bitcoin.com).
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

fn address_derivation_path(
    scheme: BchDerivationScheme,
    chain: BchChain,
    index: u32,
) -> BchResult<DerivationPath> {
    let idx = ChildNumber::from_normal_idx(index)
        .map_err(|e| BchError::InvalidArgument(format!("invalid BIP-44 index {index}: {e}")))?;
    Ok(DerivationPath::from(vec![
        ChildNumber::from_hardened_idx(44).expect("valid hardened 44"),
        ChildNumber::from_hardened_idx(scheme.coin_type()).expect("valid hardened coin_type"),
        ChildNumber::from_hardened_idx(0).expect("valid hardened account 0"),
        ChildNumber::from_normal_idx(chain.as_u32()).expect("valid branch"),
        idx,
    ]))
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
    let secp = Secp256k1::new();
    let root = Xpriv::new_master(network.bitcoin_network(), master_seed)
        .map_err(|e| BchError::Crypto(format!("BIP-32 master key derivation failed: {e}")))?;
    let account_xpriv = root
        .derive_priv(&secp, &account_derivation_path(scheme))
        .map_err(|e| BchError::Crypto(format!("BIP-44 account derivation failed: {e}")))?;
    let xpub = Xpub::from_priv(&secp, &account_xpriv);
    Ok(xpub.to_string())
}

/// Derive public CashAddr & Electrum scripthash metadata at `m/44'/{coin}'/0'/{chain}/{index}`.
pub fn derive_bch_address(
    master_seed: &[u8; 64],
    network: BchNetwork,
    scheme: BchDerivationScheme,
    chain: BchChain,
    index: u32,
) -> BchResult<DerivedBchAddress> {
    let secp = Secp256k1::new();
    let root = Xpriv::new_master(network.bitcoin_network(), master_seed)
        .map_err(|e| BchError::Crypto(format!("BIP-32 master key derivation failed: {e}")))?;
    let path = address_derivation_path(scheme, chain, index)?;
    let child = root
        .derive_priv(&secp, &path)
        .map_err(|e| BchError::Crypto(format!("BIP-44 address derivation failed: {e}")))?;
    let pubkey = PublicKey::from_secret_key(&secp, &child.private_key);
    let compressed = pubkey.serialize();
    let hash20: [u8; 20] = *hash160::Hash::hash(&compressed).as_byte_array();
    let cashaddr = encode_cashaddr_p2pkh(network.cashaddr_network(), &hash20);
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

/// Derive a transient zeroized 32-byte private key + 33-byte compressed public key for signing.
pub fn derive_bch_signing_key(
    master_seed: &[u8; 64],
    network: BchNetwork,
    scheme: BchDerivationScheme,
    chain: BchChain,
    index: u32,
) -> BchResult<(Zeroizing<[u8; 32]>, Vec<u8>)> {
    let secp = Secp256k1::new();
    let root = Xpriv::new_master(network.bitcoin_network(), master_seed)
        .map_err(|e| BchError::Crypto(format!("BIP-32 master key derivation failed: {e}")))?;
    let path = address_derivation_path(scheme, chain, index)?;
    let child = root
        .derive_priv(&secp, &path)
        .map_err(|e| BchError::Crypto(format!("BIP-44 signing key derivation failed: {e}")))?;
    let secret = Zeroizing::new(child.private_key.secret_bytes());
    let pubkey = PublicKey::from_secret_key(&secp, &child.private_key)
        .serialize()
        .to_vec();
    Ok((secret, pubkey))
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
    let expected_net = network.bitcoin_network();
    if privkey.network != expected_net.into() {
        return Err(BchError::InvalidAddress(format!(
            "WIF network mismatch for {:?}",
            network
        )));
    }
    let secp = Secp256k1::new();
    let sk = SecretKey::from_slice(&privkey.inner.secret_bytes())
        .map_err(|e| BchError::Crypto(format!("invalid secp256k1 scalar: {e}")))?;
    let pk = PublicKey::from_secret_key(&secp, &sk);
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
        secret_key: Zeroizing::new(privkey.inner.secret_bytes()),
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
}
