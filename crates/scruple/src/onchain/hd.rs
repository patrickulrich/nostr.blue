//! Deterministic `scruple-hd-v1` SQIsign Round-3 Level 1 HD key derivation.
//!
//! Convention matching the Scruple L1 wallet & SDK:
//! - Even indices (`0, 2, 4, ...`) = external receive addresses
//! - Odd indices (`1, 3, 5, ...`) = internal change addresses
//! - Discovery gap limit = 20 consecutive unused addresses per chain.
//! - SIP-0003 sub-seeds: a 64-byte `sub_seed` derived via `scruple_cash_core::subseed::derive_sub_seed`
//!   replaces `master_seed` directly in every L1 receive/change and multisig derivation.

use scruple_cash_core::{
    address_hash_from_pubkey, derive_child_seed, format_address_bech32m, generate_keypair_from_seed,
    Hash32, Network, ADDR_VERSION_SQISIGN_L1, PK_LEN,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// Standard HD discovery gap limit per chain (receive / change).
pub const HD_GAP_LIMIT: u32 = 20;

/// Derive a 32-byte child keygen seed for a deterministic multisig HD keypool slot
/// `(account, index)`.
///
/// - When `account == 0 && index == 0`, returns `derive_child_seed(master_seed, 0)` for 100%
///   backwards compatibility with single-address vaults (`scruple-hd-v1`).
/// - Otherwise computes `BLAKE3("scruple-ms-hd-v1" || master_seed[64] || account_le || index_le)`.
pub fn derive_multisig_child_seed(master_seed: &[u8; 64], account: u32, index: u32) -> [u8; 32] {
    if account == 0 && index == 0 {
        return derive_child_seed(master_seed, 0);
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"scruple-ms-hd-v1");
    hasher.update(master_seed);
    hasher.update(&account.to_le_bytes());
    hasher.update(&index.to_le_bytes());
    *hasher.finalize().as_bytes()
}

/// Deterministically derive a SQIsign Round-3 Level 1 keypair for multisig HD `(account, index)`.
pub fn derive_multisig_keypair(
    master_seed: &[u8; 64],
    account: u32,
    index: u32,
) -> ([u8; PK_LEN], Zeroizing<Vec<u8>>) {
    let child_seed = Zeroizing::new(derive_multisig_child_seed(master_seed, account, index));
    generate_keypair_from_seed(*child_seed)
}

/// Deterministically derive ONLY the 83-byte SQIsign Level 1 public key for multisig HD
/// `(account, index)`, immediately zeroizing the temporary secret key.
pub fn derive_multisig_pubkey(master_seed: &[u8; 64], account: u32, index: u32) -> [u8; PK_LEN] {
    let (pk, _sk) = derive_multisig_keypair(master_seed, account, index);
    pk
}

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

    #[test]
    fn matches_upstream_scruple_golden_hd_vectors() {
        // Pinned directly against upstream `scruple/src/crypto.rs` golden vectors for `sqisign-rs =0.6.1`.
        let (pk_seed42, _) = generate_keypair_from_seed([0x42u8; 32]);
        assert_eq!(
            hex::encode(pk_seed42),
            "3efeddff16d4434f6093a6bc1bffae53bdb57bb71c20dfb673dfa2545053b2ecb504853439a680661aa50641441b2559dcf17639ae3574b1d0e77e604dab527a0d3d86bf99c4ed3b51b95ee55613874bb62d08",
            "generate_keypair_from_seed([0x42; 32]) golden pubkey drifted!"
        );

        let master = [0x11u8; 64];
        let (pk_hd0, _) = generate_keypair_from_seed(derive_child_seed(&master, 0));
        assert_eq!(
            hex::encode(pk_hd0),
            "f7510d52ac6a1a6593c2ddc5b898e8207e11aab65b0dc31826530e7a4e4b304b945a16a642d3d07d1189b93f1507ba97eb348f6a70f56e1b286185b002cd96ba04c190b35c17630e76a0923ec4f2bceff52f05",
            "scruple-hd-v1 index 0 golden pubkey drifted!"
        );

        // Compatibility invariant: multisig `(account=0, index=0)` MUST equal `scruple-hd-v1(0)`.
        assert_eq!(derive_multisig_pubkey(&master, 0, 0), pk_hd0);

        let pk_ms12 = derive_multisig_pubkey(&master, 1, 2);
        assert_eq!(
            hex::encode(pk_ms12),
            "32e7d19b4d7edfe05b527f2e53238b3b4d1b664c46e116091e582b888e7261fb9a2e59608205a20a2e6004c1980e1bbce36472d990d0bba299c495a2dca593af1a191777deb15083027f1701aba27baae12d05",
            "scruple-ms-hd-v1 (account=1, index=2) golden pubkey drifted!"
        );
    }

    #[test]
    fn sip0003_subseed_l1_derivation_matches_golden_vector_and_isolates_compartments() {
        use scruple_cash_core::subseed::derive_sub_seed;

        let master = [0x11u8; 64];
        let sub1 = derive_sub_seed(&master, 1).unwrap();
        let sub2 = derive_sub_seed(&master, 2).unwrap();

        // SIP-0003 §3.6 Vector A normative L1 child seed at index 0 for subseed slot 1.
        assert_eq!(
            hex::encode(derive_child_seed(&sub1, 0)),
            "49e7a30ec8b397aec61f3fe1cab286ef4e95871d1c8edf98c5d49e0d04bbb44c"
        );

        let (root_rx0, root_pk0, _, _) = derive_l1_keypair(&master, Network::Mainnet, 0);
        let (sub1_rx0, sub1_pk0, _, _) = derive_l1_keypair(&sub1, Network::Mainnet, 0);
        let (sub2_rx0, sub2_pk0, _, _) = derive_l1_keypair(&sub2, Network::Mainnet, 0);

        assert_ne!(root_rx0.address, sub1_rx0.address);
        assert_ne!(root_rx0.address, sub2_rx0.address);
        assert_ne!(sub1_rx0.address, sub2_rx0.address);
        assert_ne!(root_pk0, sub1_pk0);
        assert_ne!(sub1_pk0, sub2_pk0);
        assert_ne!(
            derive_multisig_pubkey(&master, 0, 0),
            derive_multisig_pubkey(&sub1, 0, 0)
        );
        assert_ne!(
            derive_multisig_pubkey(&sub1, 0, 0),
            derive_multisig_pubkey(&sub2, 0, 0)
        );
    }
}
