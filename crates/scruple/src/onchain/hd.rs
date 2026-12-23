//! Deterministic `scruple-hd-v1` SQIsign Round-3 Level 1 HD key derivation.
//!
//! Convention matching the Scruple L1 wallet & SDK:
//! - Even indices (`0, 2, 4, ...`) = external receive addresses
//! - Odd indices (`1, 3, 5, ...`) = internal change addresses
//! - Discovery gap limit = 20 consecutive unused addresses per chain.

use scruple_cash_core::{
    address_hash_from_pubkey, derive_child_seed, format_address_bech32m, generate_keypair_from_seed,
    Hash32, Network, ADDR_VERSION_SQISIGN_L1, PK_LEN,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// Standard HD discovery gap limit per chain (receive / change).
pub const HD_GAP_LIMIT: u32 = 20;

/// Cached public metadata for one derived Scruple L1 HD address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedL1Address {
    pub index: u32,
    pub is_change: bool,
    pub pubkey_hex: String,
    pub addr_hash_hex: String,
    pub address: String,
}

/// Derive the full SQIsign keypair + Bech32m address at HD `index` from `master_seed`.
pub fn derive_l1_keypair(
    master_seed: &[u8; 64],
    network: Network,
    index: u32,
) -> (DerivedL1Address, [u8; PK_LEN], Zeroizing<Vec<u8>>, Hash32) {
    let child_seed = derive_child_seed(master_seed, index);
    let (pk, sk) = generate_keypair_from_seed(child_seed);
    let addr_hash = address_hash_from_pubkey(&pk);
    let address = format_address_bech32m(network, ADDR_VERSION_SQISIGN_L1, &addr_hash);
    let meta = DerivedL1Address {
        index,
        is_change: index % 2 == 1,
        pubkey_hex: hex::encode(pk),
        addr_hash_hex: hex::encode(addr_hash),
        address,
    };
    (meta, pk, sk, addr_hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use scruple_cash_core::{mnemonic_to_master_seed, parse_mnemonic_24, parse_bech32m_for_network};

    const TEST_24W: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";

    #[test]
    fn hd_derivation_is_deterministic_and_bech32m_valid() {
        let m = parse_mnemonic_24(TEST_24W).unwrap();
        let seed = mnemonic_to_master_seed(&m, "");
        let (rx0, pk0, _, h0) = derive_l1_keypair(&seed, Network::Mainnet, 0);
        let (rx0_b, pk0_b, _, h0_b) = derive_l1_keypair(&seed, Network::Mainnet, 0);
        let (chg0, _, _, _) = derive_l1_keypair(&seed, Network::Mainnet, 1);

        assert_eq!(rx0, rx0_b);
        assert_eq!(pk0, pk0_b);
        assert_eq!(h0, h0_b);
        assert!(!rx0.is_change);
        assert!(chg0.is_change);
        assert!(rx0.address.starts_with("xsl1p"));
        let (ver, parsed_hash) = parse_bech32m_for_network(&rx0.address, Network::Mainnet).unwrap();
        assert_eq!(ver, ADDR_VERSION_SQISIGN_L1);
        assert_eq!(parsed_hash, h0);
    }
}
