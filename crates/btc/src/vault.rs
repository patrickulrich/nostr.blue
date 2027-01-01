//! ChaCha20-Poly1305 AEAD (`NBL1`) encrypted wallet state persistence for Dual Bitcoin L1
//! (Funding Key SegWit + NIP-BC Taproot).
//!
//! Mirrors `crates/bch/src/crypto_envelope.rs`:
//! - Magic prefix `b"NBL1"` + 12-byte OS-random nonce + ChaCha20-Poly1305 ciphertext
//! - Key derived via `BLAKE3("nostrblue-btc-vault-v1" || domain_tag || key_material)`
//! - `domain_tag` bound as authenticated associated data (AAD)

use std::collections::{BTreeMap, BTreeSet};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::hd::Bip84AddressBookState;
use crate::tx::{BtcUtxo, SpendLockTable, WalletMode};
use crate::{BtcError, BtcResult};

const ENVELOPE_MAGIC: &[u8; 4] = b"NBL1";
const NONCE_LEN: usize = 12;

/// Platform-agnostic encrypted key-value persistence trait (IndexedDB on Web, file on Native).
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
pub trait BtcVaultStorage: Send + Sync {
    async fn load_blob(&self, key: &str) -> BtcResult<Option<Vec<u8>>>;
    async fn save_blob(&self, key: &str, data: &[u8]) -> BtcResult<()>;
    async fn delete_blob(&self, key: &str) -> BtcResult<()>;
}

fn derive_vault_key(key_material: &[u8], domain_tag: &str) -> Zeroizing<[u8; 32]> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"nostrblue-btc-vault-v1");
    hasher.update(domain_tag.as_bytes());
    hasher.update(key_material);
    Zeroizing::new(*hasher.finalize().as_bytes())
}

/// Serialize `value` as JSON and seal it with ChaCha20-Poly1305 AEAD (`NBL1`).
pub fn seal_vault_json<T: Serialize>(
    key_material: &[u8],
    domain_tag: &str,
    value: &T,
) -> BtcResult<Vec<u8>> {
    if key_material.is_empty() {
        return Err(BtcError::Crypto("vault key material cannot be empty".into()));
    }
    let plaintext = Zeroizing::new(
        serde_json::to_vec(value)
            .map_err(|e| BtcError::Storage(format!("serialize BTC vault state: {e}")))?,
    );
    let key = derive_vault_key(key_material, domain_tag);
    let mut nonce_bytes = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce_bytes);

    let cipher = ChaCha20Poly1305::new(Key::from_slice(key.as_ref()));
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext.as_slice(),
                aad: domain_tag.as_bytes(),
            },
        )
        .map_err(|_| BtcError::Crypto("BTC vault AEAD seal failed".into()))?;

    let mut out = Vec::with_capacity(ENVELOPE_MAGIC.len() + NONCE_LEN + ciphertext.len());
    out.extend_from_slice(ENVELOPE_MAGIC);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Authenticate, decrypt, and deserialize an `NBL1` blob produced by [`seal_vault_json`].
pub fn open_vault_json<T: DeserializeOwned>(
    key_material: &[u8],
    domain_tag: &str,
    blob: &[u8],
) -> BtcResult<T> {
    if key_material.is_empty() {
        return Err(BtcError::Crypto("vault key material cannot be empty".into()));
    }
    let header_len = ENVELOPE_MAGIC.len() + NONCE_LEN;
    if blob.len() <= header_len || &blob[..4] != ENVELOPE_MAGIC {
        return Err(BtcError::Storage(
            "invalid or corrupted encrypted BTC vault envelope".into(),
        ));
    }
    let nonce_bytes = &blob[4..header_len];
    let ciphertext = &blob[header_len..];
    let key = derive_vault_key(key_material, domain_tag);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key.as_ref()));
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                Nonce::from_slice(nonce_bytes),
                Payload {
                    msg: ciphertext,
                    aad: domain_tag.as_bytes(),
                },
            )
            .map_err(|_| {
                BtcError::Crypto(
                    "BTC vault decryption failed (wrong key material or tampered storage)".into(),
                )
            })?,
    );
    serde_json::from_slice(plaintext.as_slice())
        .map_err(|e| BtcError::Storage(format!("corrupt decrypted BTC vault state: {e}")))
}

/// Direction of a historical Bitcoin L1 transaction relative to the sub-wallet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BtcTxDirection {
    Incoming,
    Outgoing,
    SelfTransfer,
}

/// Compact persisted transaction history entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtcTxHistoryEntry {
    pub txid: String,
    pub wallet_mode: WalletMode,
    pub direction: BtcTxDirection,
    pub net_sats: i64,
    pub fee_sats: u64,
    pub confirmed: bool,
    pub block_height: Option<u64>,
    pub block_time: Option<u64>,
    #[serde(default)]
    pub memo: Option<String>,
}

/// Complete encrypted-at-rest state for Dual Bitcoin L1 sub-wallets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtcVaultState {
    pub version: u32,
    #[serde(default)]
    pub funding_address_book: Bip84AddressBookState,
    #[serde(default)]
    pub funding_utxos: Vec<BtcUtxo>,
    #[serde(default)]
    pub nipbc_pubkey_hex: Option<String>,
    #[serde(default)]
    pub nipbc_address: Option<String>,
    #[serde(default)]
    pub nipbc_utxos: Vec<BtcUtxo>,
    #[serde(default)]
    pub spend_locks: SpendLockTable,
    #[serde(default)]
    pub utxo_labels: BTreeMap<String, String>,
    #[serde(default)]
    pub frozen_utxos: BTreeSet<String>,
    #[serde(default)]
    pub tx_history: Vec<BtcTxHistoryEntry>,
    #[serde(default)]
    pub custom_esplora_url: Option<String>,
    #[serde(default)]
    pub tip_height: u64,
    #[serde(default)]
    pub last_sync_secs: Option<u64>,
}

impl Default for BtcVaultState {
    fn default() -> Self {
        Self {
            version: 1,
            funding_address_book: Bip84AddressBookState::default(),
            funding_utxos: Vec::new(),
            nipbc_pubkey_hex: None,
            nipbc_address: None,
            nipbc_utxos: Vec::new(),
            spend_locks: SpendLockTable::default(),
            utxo_labels: BTreeMap::new(),
            frozen_utxos: BTreeSet::new(),
            tx_history: Vec::new(),
            custom_esplora_url: None,
            tip_height: 0,
            last_sync_secs: None,
        }
    }
}

impl BtcVaultState {
    /// Re-apply persisted `frozen_utxos` and `utxo_labels` onto both UTXO sets after sync.
    pub fn apply_utxo_metadata(&mut self) {
        for u in self
            .funding_utxos
            .iter_mut()
            .chain(self.nipbc_utxos.iter_mut())
        {
            let key = u.outpoint_key();
            u.frozen = self.frozen_utxos.contains(&key);
            u.label = self.utxo_labels.get(&key).cloned();
        }
    }

    pub fn set_utxo_frozen(&mut self, outpoint: &str, frozen: bool) {
        let key = outpoint.trim().to_ascii_lowercase();
        if frozen {
            self.frozen_utxos.insert(key);
        } else {
            self.frozen_utxos.remove(&key);
        }
        self.apply_utxo_metadata();
    }

    pub fn set_utxo_label(&mut self, outpoint: &str, label: Option<String>) {
        let key = outpoint.trim().to_ascii_lowercase();
        match label.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            Some(clean) => {
                self.utxo_labels.insert(key, clean);
            }
            None => {
                self.utxo_labels.remove(&key);
            }
        }
        self.apply_utxo_metadata();
    }

    /// Return `(confirmed_sats, unconfirmed_sats)` for the Funding Key SegWit sub-wallet.
    pub fn funding_balance_sats(&self) -> (u64, u64) {
        balance_pair(&self.funding_utxos)
    }

    /// Return `(confirmed_sats, unconfirmed_sats)` for the NIP-BC Taproot sub-wallet.
    pub fn nipbc_balance_sats(&self) -> (u64, u64) {
        balance_pair(&self.nipbc_utxos)
    }

    pub fn seal(&self, key_material: &[u8], domain_tag: &str) -> BtcResult<Vec<u8>> {
        seal_vault_json(key_material, domain_tag, self)
    }

    pub fn open(key_material: &[u8], domain_tag: &str, blob: &[u8]) -> BtcResult<Self> {
        open_vault_json(key_material, domain_tag, blob)
    }
}

fn balance_pair(utxos: &[BtcUtxo]) -> (u64, u64) {
    let mut conf = 0u64;
    let mut unconf = 0u64;
    for u in utxos {
        if u.confirmed {
            conf = conf.saturating_add(u.value_sats);
        } else {
            unconf = unconf.saturating_add(u.value_sats);
        }
    }
    (conf, unconf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_seal_open_roundtrip_and_tamper_rejection() {
        let mut state = BtcVaultState {
            tip_height: 890_123,
            custom_esplora_url: Some("http://my-node.onion/api".to_string()),
            ..BtcVaultState::default()
        };
        state.set_utxo_frozen(&format!("{}:0", "aa".repeat(32)), true);
        state.set_utxo_label(&format!("{}:0", "aa".repeat(32)), Some("Cold savings".into()));

        let seed = [0x77u8; 64];
        let sealed = state.seal(&seed, "btc_vault_v1").unwrap();
        assert_eq!(&sealed[..4], b"NBL1");

        let opened = BtcVaultState::open(&seed, "btc_vault_v1", &sealed).unwrap();
        assert_eq!(opened, state);

        // Wrong domain tag or key fails authentication
        assert!(BtcVaultState::open(&seed, "wrong_domain", &sealed).is_err());
        assert!(BtcVaultState::open(&[0x88u8; 64], "btc_vault_v1", &sealed).is_err());

        // Single bit flip in ciphertext fails authentication
        let mut tampered = sealed;
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(BtcVaultState::open(&seed, "btc_vault_v1", &tampered).is_err());
    }
}
