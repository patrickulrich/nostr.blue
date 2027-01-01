//! ChaCha20-Poly1305 AEAD (`NBL1`) encrypted wallet state persistence for Dual Bitcoin L1
//! (Funding Key SegWit + NIP-BC Taproot).
//!
//! Mirrors `crates/bch/src/crypto_envelope.rs`:
//! - Magic prefix `b"NBL1"` + 12-byte OS-random nonce + ChaCha20-Poly1305 ciphertext
//! - Key derived via `BLAKE3("nostrblue-btc-vault-v1" || domain_tag || key_material)`
//! - `domain_tag` bound as authenticated associated data (AAD)

use std::collections::{BTreeMap, BTreeSet, HashSet};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::esplora::EsploraTx;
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

    /// Merge Esplora transactions for `wallet_mode` into `self.tx_history`, preserving existing
    /// user memos and any local unconfirmed transactions not yet indexed by Esplora.
    pub fn merge_esplora_txs_into_history(
        &mut self,
        txs: &[EsploraTx],
        wallet_mode: WalletMode,
        owned_scripts_lower: &HashSet<String>,
    ) {
        let mut existing_memos: BTreeMap<(String, u8), Option<String>> = BTreeMap::new();
        for h in &self.tx_history {
            let mode_ord = match h.wallet_mode {
                WalletMode::FundingKeySegwit => 0,
                WalletMode::NipBcTaproot => 1,
            };
            existing_memos.insert((h.txid.to_ascii_lowercase(), mode_ord), h.memo.clone());
        }

        let mode_ord = match wallet_mode {
            WalletMode::FundingKeySegwit => 0,
            WalletMode::NipBcTaproot => 1,
        };

        let mut fresh_for_mode: BTreeMap<String, BtcTxHistoryEntry> = BTreeMap::new();
        for tx in txs {
            let norm_txid = tx.txid.trim().to_ascii_lowercase();
            let mut ours_in = 0u64;
            let mut has_ours_in = false;
            for vin in &tx.vin {
                if let Some(ref prev) = vin.prevout
                    && owned_scripts_lower.contains(&prev.scriptpubkey.to_ascii_lowercase())
                {
                    has_ours_in = true;
                    ours_in = ours_in.saturating_add(prev.value);
                }
            }
            let mut ours_out = 0u64;
            let mut external_out = 0u64;
            for vout in &tx.vout {
                if owned_scripts_lower.contains(&vout.scriptpubkey.to_ascii_lowercase()) {
                    ours_out = ours_out.saturating_add(vout.value);
                } else {
                    external_out = external_out.saturating_add(vout.value);
                }
            }

            let (direction, net_sats) = if has_ours_in && external_out == 0 {
                (BtcTxDirection::SelfTransfer, -(tx.fee as i64))
            } else if has_ours_in {
                let delta = (ours_out as i64).saturating_sub(ours_in as i64);
                (BtcTxDirection::Outgoing, delta)
            } else {
                (BtcTxDirection::Incoming, ours_out as i64)
            };

            let memo = existing_memos
                .get(&(norm_txid.clone(), mode_ord))
                .cloned()
                .flatten();

            fresh_for_mode.insert(
                norm_txid.clone(),
                BtcTxHistoryEntry {
                    txid: norm_txid,
                    wallet_mode,
                    direction,
                    net_sats,
                    fee_sats: tx.fee,
                    confirmed: tx.status.confirmed,
                    block_height: tx.status.block_height,
                    block_time: tx.status.block_time,
                    memo,
                },
            );
        }

        // Preserve any unconfirmed local entries for this mode whose txid isn't yet returned by Esplora.
        for prev in &self.tx_history {
            if prev.wallet_mode == wallet_mode {
                let norm = prev.txid.to_ascii_lowercase();
                if !prev.confirmed && !fresh_for_mode.contains_key(&norm) {
                    fresh_for_mode.insert(norm, prev.clone());
                }
            }
        }

        self.tx_history.retain(|h| h.wallet_mode != wallet_mode);
        self.tx_history.extend(fresh_for_mode.into_values());
    }

    /// Record an optimistic local outgoing/self-transfer entry in `self.tx_history` immediately
    /// after broadcast (across both Native and Web Worker backends).
    #[allow(clippy::too_many_arguments)]
    pub fn record_local_broadcast_history(
        &mut self,
        wallet_mode: WalletMode,
        txid: &str,
        recipient_total_sats: u64,
        fee_sats: u64,
        is_self: bool,
        now_secs: u64,
    ) {
        let norm = txid.trim().to_ascii_lowercase();
        self.tx_history
            .retain(|h| !(h.wallet_mode == wallet_mode && h.txid.eq_ignore_ascii_case(&norm)));
        let direction = if is_self {
            BtcTxDirection::SelfTransfer
        } else {
            BtcTxDirection::Outgoing
        };
        let net_sats = -(recipient_total_sats.saturating_add(fee_sats) as i64);
        self.tx_history.push(BtcTxHistoryEntry {
            txid: norm,
            wallet_mode,
            direction,
            net_sats,
            fee_sats,
            confirmed: false,
            block_height: None,
            block_time: Some(now_secs),
            memo: None,
        });
    }

    /// Record an optimistic local incoming transaction (e.g., swept from an archived legacy key).
    pub fn record_local_incoming_history(
        &mut self,
        wallet_mode: WalletMode,
        txid: &str,
        received_sats: u64,
        fee_sats: u64,
        now_secs: u64,
    ) {
        let norm = txid.trim().to_ascii_lowercase();
        self.tx_history
            .retain(|h| !(h.wallet_mode == wallet_mode && h.txid.eq_ignore_ascii_case(&norm)));
        self.tx_history.push(BtcTxHistoryEntry {
            txid: norm,
            wallet_mode,
            direction: BtcTxDirection::Incoming,
            net_sats: received_sats as i64,
            fee_sats,
            confirmed: false,
            block_height: None,
            block_time: Some(now_secs),
            memo: None,
        });
    }

    /// Reconcile `self.spend_locks` against live UTXOs and Esplora-observed transactions.
    ///
    /// - Confirmed transactions release their spend lock.
    /// - Mempool transactions clear `ambiguous` and release once none of their spent outpoints
    ///   appear in the live UTXO set.
    /// - Ambiguous locks not seen on Esplora stay locked until explicitly verified via
    ///   `EsploraClient::check_tx_status` (`HTTP 404`) + user-confirmed `ReleaseSpendLock`.
    pub fn reconcile_spend_locks(&mut self, seen_txs: &[&EsploraTx]) {
        let live_outpoints: HashSet<String> = self
            .funding_utxos
            .iter()
            .chain(self.nipbc_utxos.iter())
            .map(BtcUtxo::outpoint_key)
            .collect();
        let seen_map: BTreeMap<String, bool> = seen_txs
            .iter()
            .map(|t| (t.txid.trim().to_ascii_lowercase(), t.status.confirmed))
            .collect();

        let mut to_release = Vec::new();
        for (txid, entry) in &mut self.spend_locks.entries {
            if let Some(&confirmed) = seen_map.get(txid) {
                entry.ambiguous = false;
                if confirmed || !entry.outpoints.iter().any(|op| live_outpoints.contains(op)) {
                    to_release.push(txid.clone());
                }
            } else if !entry.ambiguous
                && !entry.outpoints.iter().any(|op| live_outpoints.contains(op))
            {
                to_release.push(txid.clone());
            }
        }
        for txid in to_release {
            self.spend_locks.release_tx(&txid);
        }
    }
}

/// Outcome of loading a standalone NIP-BC vault slot (`btc_nipbc_{pk}`) across watch-only and
/// local-signing modes without ever silently wiping unreadable blobs.
#[derive(Debug)]
pub struct NipbcVaultLoadOutcome {
    pub vault: BtcVaultState,
    /// Canonical key material (`internal_pubkey.serialize()`) shared across watch-only and signing modes.
    pub canonical_key_material: Zeroizing<Vec<u8>>,
    /// `false` if an existing non-empty blob failed decryption; callers MUST NOT overwrite storage.
    pub can_persist_to_slot: bool,
    /// `true` when an older vault encrypted under `internal_secret_bytes()` was seamlessly migrated.
    pub migrated_from_legacy_key: bool,
}

/// Open or migrate a standalone NIP-BC vault blob while preserving metadata across watch-only
/// and local-signing mode switches.
///
/// Uses `internal_pubkey_bytes` as canonical vault key material in BOTH modes so switching between
/// watch-only (`InitNipbcWatchOnly`) and local signing (`InitNipbcSigning`) preserves cached UTXOs,
/// labels, frozen flags, spend locks, history, and custom Esplora settings.
/// If an existing blob was sealed under the legacy signing-mode key (`legacy_secret_bytes`),
/// local-signing mode decrypts and migrates it transparently; watch-only mode leaves any unreadable
/// non-empty blob untouched (`can_persist_to_slot = false`) rather than silently overwriting it.
pub fn open_nipbc_vault_preserving_metadata(
    internal_pubkey_bytes: &[u8; 32],
    legacy_secret_bytes: Option<&[u8; 32]>,
    domain_tag: &str,
    existing_blob: Option<&[u8]>,
) -> NipbcVaultLoadOutcome {
    let canonical_key_material = Zeroizing::new(internal_pubkey_bytes.to_vec());
    let Some(blob) = existing_blob.filter(|b| !b.is_empty()) else {
        return NipbcVaultLoadOutcome {
            vault: BtcVaultState::default(),
            canonical_key_material,
            can_persist_to_slot: true,
            migrated_from_legacy_key: false,
        };
    };

    if let Ok(vault) = BtcVaultState::open(canonical_key_material.as_slice(), domain_tag, blob) {
        return NipbcVaultLoadOutcome {
            vault,
            canonical_key_material,
            can_persist_to_slot: true,
            migrated_from_legacy_key: false,
        };
    }

    if let Some(legacy_sk) = legacy_secret_bytes
        && let Ok(vault) = BtcVaultState::open(legacy_sk.as_slice(), domain_tag, blob)
    {
        return NipbcVaultLoadOutcome {
            vault,
            canonical_key_material,
            can_persist_to_slot: true,
            migrated_from_legacy_key: true,
        };
    }

    NipbcVaultLoadOutcome {
        vault: BtcVaultState::default(),
        canonical_key_material,
        can_persist_to_slot: false,
        migrated_from_legacy_key: false,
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

    #[test]
    fn nipbc_vault_preserves_metadata_across_watch_only_and_signing_modes() {
        let domain = "nostrblue-btc-vault-v1";
        let mut sk = [0u8; 32];
        sk[31] = 0x42;
        let nipbc_key = crate::taproot::NipBcTaprootKey::from_nostr_secret_key(&sk).unwrap();
        let pub_bytes = nipbc_key.internal_pubkey().serialize();

        // 1. Start in WatchOnly mode, populate labels/frozen/esplora, seal under canonical key
        let init_watch = open_nipbc_vault_preserving_metadata(&pub_bytes, None, domain, None);
        assert!(init_watch.can_persist_to_slot);
        let mut watch_vault = init_watch.vault;
        let op = format!("{}:0", "cc".repeat(32));
        watch_vault.set_utxo_frozen(&op, true);
        watch_vault.set_utxo_label(&op, Some("Taproot Zap Savings".into()));
        watch_vault.custom_esplora_url = Some("http://selfhosted.onion/api".into());
        let sealed = watch_vault
            .seal(init_watch.canonical_key_material.as_slice(), domain)
            .unwrap();

        // 2. Switch to LocalKey signing mode -> preserves 100% of metadata!
        let loaded_signing = open_nipbc_vault_preserving_metadata(
            &pub_bytes,
            Some(nipbc_key.internal_secret_bytes()),
            domain,
            Some(&sealed),
        );
        assert!(loaded_signing.can_persist_to_slot);
        assert!(!loaded_signing.migrated_from_legacy_key);
        assert_eq!(loaded_signing.vault.utxo_labels.get(&op).map(String::as_str), Some("Taproot Zap Savings"));
        assert!(loaded_signing.vault.frozen_utxos.contains(&op));
        assert_eq!(
            loaded_signing.vault.custom_esplora_url.as_deref(),
            Some("http://selfhosted.onion/api")
        );

        // 3. Re-seal in signing mode and switch BACK to WatchOnly -> preserves 100% of metadata!
        let resealed = loaded_signing
            .vault
            .seal(loaded_signing.canonical_key_material.as_slice(), domain)
            .unwrap();
        let loaded_watch_again =
            open_nipbc_vault_preserving_metadata(&pub_bytes, None, domain, Some(&resealed));
        assert!(loaded_watch_again.can_persist_to_slot);
        assert_eq!(loaded_watch_again.vault, watch_vault);

        // 4. Legacy blob encrypted with raw secret key:
        //    - WatchOnly refuses to overwrite (can_persist_to_slot == false)
        //    - LocalKey decrypts & flags migrated_from_legacy_key == true
        let legacy_sealed = watch_vault
            .seal(nipbc_key.internal_secret_bytes().as_slice(), domain)
            .unwrap();
        let watch_on_legacy =
            open_nipbc_vault_preserving_metadata(&pub_bytes, None, domain, Some(&legacy_sealed));
        assert!(!watch_on_legacy.can_persist_to_slot);

        let signing_migrated = open_nipbc_vault_preserving_metadata(
            &pub_bytes,
            Some(nipbc_key.internal_secret_bytes()),
            domain,
            Some(&legacy_sealed),
        );
        assert!(signing_migrated.can_persist_to_slot);
        assert!(signing_migrated.migrated_from_legacy_key);
        assert_eq!(signing_migrated.vault, watch_vault);
    }

    #[test]
    fn reconcile_spend_locks_and_history_handles_confirmed_mempool_and_ambiguous() {
        use crate::esplora::{EsploraTxStatus, EsploraTxVin, EsploraTxVout};
        use crate::tx::UtxoDerivation;

        let mut vault = BtcVaultState::default();
        let op_utxo = BtcUtxo {
            txid: "aa".repeat(32),
            vout: 0,
            value_sats: 50_000,
            script_pubkey_hex: "0014".to_string() + &"11".repeat(20),
            address: "bc1qtest".into(),
            confirmed: true,
            block_height: Some(880_000),
            derivation: UtxoDerivation::Bip84 {
                chain: crate::hd::Bip84Chain::External,
                index: 0,
            },
            frozen: false,
            label: None,
        };
        vault.funding_utxos.push(op_utxo.clone());

        let tx_confirmed = "11".repeat(32);
        let tx_ambig_unseen = "22".repeat(32);
        let op_spent = format!("{}:0", "bb".repeat(32));
        vault
            .spend_locks
            .lock_outpoints(&tx_confirmed, vec![op_spent], 1_700_000_000)
            .unwrap();
        vault
            .spend_locks
            .lock_outpoints(&tx_ambig_unseen, vec![op_utxo.outpoint_key()], 1_700_000_001)
            .unwrap();
        vault.spend_locks.mark_ambiguous(&tx_ambig_unseen);

        let seen = EsploraTx {
            txid: tx_confirmed.clone(),
            version: 2,
            locktime: 0,
            vin: vec![EsploraTxVin {
                txid: "bb".repeat(32),
                vout: 0,
                prevout: Some(EsploraTxVout {
                    scriptpubkey: op_utxo.script_pubkey_hex.clone(),
                    scriptpubkey_address: Some(op_utxo.address.clone()),
                    value: 50_000,
                }),
                sequence: 0xfffffffd,
            }],
            vout: vec![EsploraTxVout {
                scriptpubkey: "0014".to_string() + &"22".repeat(20),
                scriptpubkey_address: None,
                value: 49_000,
            }],
            size: 140,
            weight: 560,
            fee: 1_000,
            status: EsploraTxStatus {
                confirmed: true,
                block_height: Some(880_010),
                block_hash: None,
                block_time: Some(1_700_000_500),
            },
        };

        let mut owned = HashSet::new();
        owned.insert(op_utxo.script_pubkey_hex.clone());
        vault.merge_esplora_txs_into_history(
            std::slice::from_ref(&seen),
            WalletMode::FundingKeySegwit,
            &owned,
        );
        vault.reconcile_spend_locks(&[&seen]);

        // Confirmed tx lock is released; unseen ambiguous lock stays held!
        assert!(!vault.spend_locks.entries.contains_key(&tx_confirmed));
        assert!(vault.spend_locks.entries.contains_key(&tx_ambig_unseen));
        assert!(vault.spend_locks.entries[&tx_ambig_unseen].ambiguous);
        assert_eq!(vault.tx_history.len(), 1);
        assert_eq!(vault.tx_history[0].direction, BtcTxDirection::Outgoing);
        assert_eq!(vault.tx_history[0].net_sats, -50_000);
    }
}
