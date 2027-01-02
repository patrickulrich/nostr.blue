//! Encrypted Scruple L1 On-Chain Wallet state & high-level engine.
//!
//! Combines `scruple-hd-v1` deterministic SQIsign derivation (even receive / odd change,
//! gap limit 20), batched `scruple-electrum` sync, UTXO coin control (freezing),
//! canonical single-sig sends / send-max, Ownership-Proven FSS-RBF fee bumping,
//! 0-conf DSProof monitoring, and merchant L1 payment verification.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use scruple_cash_core::{
    mnemonic_to_master_seed, parse_bech32m_for_network, parse_mnemonic_24, Hash32, Network,
    ADDR_VERSION_MULTISIG_SQISIGN_L1, ADDR_VERSION_SQISIGN_L1, PK_LEN,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::crypto_envelope::{load_json_with_backup, seal_json};
use crate::ecash::{decode_sip0003_sub_seed_token, derive_sip0003_sub_seed};
use crate::error::{ScrupleError, ScrupleResult};
use crate::onchain::coin_selection::{
    estimate_single_sig_tx_bytes, outpoint_key, select_coins, select_coins_send_max,
    select_coins_with_control, select_max_fitting_coins, CoinSelectionResult, MaxFittingSelection,
    SpendableUtxo, MAX_STANDARD_TX_OUTPUTS,
};
use crate::onchain::electrum::{
    is_definite_broadcast_rejection, verify_tx_merkle_inclusion, AddressHistoryEntry, ChainTipInfo,
    DoubleSpendProofSummary, ElectrumClient, L1PaymentVerification,
};
use crate::onchain::fees::FeeRatePresets;
use crate::onchain::hd::{
    derive_l1_keypair, derive_multisig_keypair, derive_multisig_pubkey, DerivedL1Address,
    HD_GAP_LIMIT,
};
use crate::onchain::multisig::{
    MultisigDescriptor, MultisigVault, MultisigVaultSummary, PartialTx, PartialTxInspection,
    VaultBackupConfig,
};
use crate::onchain::tx::{
    build_and_sign_rbf_bump, build_and_sign_rbf_topup_bump, build_and_sign_single_sig_tx,
    rbf_required_fee, Output, SingleSigInputSpec, Transaction, Utxo, MAX_TX_IO, MAX_TX_SIZE,
};
use crate::traits::{ScrupleClock, ScrupleStorage, ScrupleTransport};
use crate::{DEFAULT_ELECTRUM_URL, L1_DUST_FLOOR_GRAINS, MIN_RELAY_FEE_PER_BYTE};

const ONCHAIN_STORAGE_DOMAIN: &str = "onchain_state_v1";

/// Maximum allowable future block timestamp drift over local wall clock (20 minutes,
/// matching consensus `MAX_FUTURE_BLOCK_TIME` in `scruple`).
pub const MAX_FUTURE_BLOCK_TIME: u64 = 1_200;

/// Aggregated Scruple L1 wallet balance summary (in `grains`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct L1BalanceSummary {
    pub confirmed_mature_grains: u64,
    pub confirmed_immature_grains: u64,
    pub frozen_grains: u64,
    pub unconfirmed_outgoing_grains: u64,
    pub spendable_grains: u64,
    pub total_grains: u64,
    pub utxo_count: usize,
}

/// Fee estimation preview for an L1 send transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct L1FeeEstimate {
    pub fee_grains: u64,
    pub fee_rate_per_byte: u64,
    pub estimated_bytes: usize,
    pub input_count: usize,
    pub change_grains: u64,
    pub sendable_amount_grains: u64,
    #[serde(default)]
    pub dust_absorbed_grains: u64,
    #[serde(default)]
    pub skipped_utxo_count: usize,
}

/// Lifecycle state of a locally tracked outgoing L1 transaction (`P1-3`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PendingTxStatus {
    #[default]
    Mempool,
    Confirmed,
    Replaced { by_txid: String },
    DroppedReorg,
    AbandonedLocally,
}

impl PendingTxStatus {
    pub fn locks_inputs(&self) -> bool {
        matches!(self, Self::Mempool)
    }
}

/// Result of broadcasting an L1 on-chain transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnChainSendResult {
    pub txid: String,
    pub amount_grains: u64,
    pub fee_grains: u64,
    pub change_grains: u64,
    pub raw_tx_hex: String,
}

/// Record of a locally broadcast unconfirmed transaction so the user can
/// Ownership-Proven FSS-RBF fee bump it before confirmation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingBroadcastTx {
    pub txid: String,
    pub raw_tx_hex: String,
    pub inputs: Vec<SpendableUtxo>,
    pub change_hd_index: Option<u32>,
    pub change_addr_hash_hex: Option<String>,
    pub fee_grains: u64,
    pub created_at_secs: u64,
    #[serde(default)]
    pub missing_mempool_syncs: u32,
    #[serde(default)]
    pub fast_fluff: bool,
    #[serde(default)]
    pub recipient_addresses: Vec<String>,
    #[serde(default)]
    pub status: PendingTxStatus,
}

/// Persisted encrypted Scruple L1 on-chain wallet state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OnChainWalletState {
    pub version: u32,
    pub network: Network,
    pub electrum_url: String,
    /// Next unused even index (`0, 2, 4, ...`).
    pub next_receive_index: u32,
    /// Next unused odd index (`1, 3, 5, ...`).
    pub next_change_index: u32,
    /// Cached derived address metadata keyed by HD index (public data only; private keys never stored).
    pub derived_addresses: BTreeMap<u32, DerivedL1Address>,
    /// Latest synced UTXO set.
    pub utxos: Vec<SpendableUtxo>,
    /// User-frozen outpoint keys (`"height:tx_index:out_index"`).
    pub frozen_outpoints: BTreeSet<String>,
    /// Latest synced transaction history (newest-first).
    pub history: Vec<AddressHistoryEntry>,
    /// Locally tracked unconfirmed outgoing transactions eligible for FSS-RBF bump.
    pub pending_outgoing: BTreeMap<String, PendingBroadcastTx>,
    /// Latest active 0-conf double-spend fraud proofs scoped to THIS wallet.
    pub dsproofs: Vec<DoubleSpendProofSummary>,
    /// Total network-wide mempool DSProof count (telemetry only; does not alarm the wallet).
    #[serde(default)]
    pub network_dsproof_count: usize,
    /// Optional user labels keyed by outpoint `"height:tx_index:out_index"`.
    #[serde(default)]
    pub utxo_labels: BTreeMap<String, String>,
    /// Optional user labels keyed by lowercase Bech32m address.
    #[serde(default)]
    pub address_labels: BTreeMap<String, String>,
    /// Saved `xsl2:` M-of-N multisig vaults (public descriptors only; zero secrets, `P2-4`).
    #[serde(default)]
    pub multisig_vaults: Vec<MultisigVault>,
    /// Cached watch-only balance `(balance_grains, utxo_count)` per vault ID.
    #[serde(default)]
    pub multisig_vault_balances: BTreeMap<String, (u64, usize)>,
    /// Last verified best block hash (for equal-height reorg detection).
    #[serde(default)]
    pub verified_tip_hash: Option<String>,
    /// Live `Eco / Normal / Priority` fee-rate presets fetched from Electrum.
    #[serde(default)]
    pub fee_presets: FeeRatePresets,
    /// Last known chain tip metadata.
    pub chain_tip: Option<ChainTipInfo>,
    /// Last successful Electrum sync timestamp (Unix seconds).
    pub last_sync_secs: u64,
    /// Optional SIP-0003 child sub-seed slot index (`>= 1`); `None` for primary root-seed vaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subseed_index: Option<u32>,
}

impl OnChainWalletState {
    pub fn new(network: Network, electrum_url: impl Into<String>) -> Self {
        Self {
            version: 1,
            network,
            electrum_url: electrum_url.into(),
            next_receive_index: 0,
            next_change_index: 1,
            derived_addresses: BTreeMap::new(),
            utxos: Vec::new(),
            frozen_outpoints: BTreeSet::new(),
            history: Vec::new(),
            pending_outgoing: BTreeMap::new(),
            dsproofs: Vec::new(),
            network_dsproof_count: 0,
            utxo_labels: BTreeMap::new(),
            address_labels: BTreeMap::new(),
            multisig_vaults: Vec::new(),
            multisig_vault_balances: BTreeMap::new(),
            verified_tip_hash: None,
            fee_presets: FeeRatePresets::default(),
            chain_tip: None,
            last_sync_secs: 0,
            subseed_index: None,
        }
    }
}

/// Pure-Rust cross-platform Scruple L1 On-Chain Wallet engine.
pub struct ScrupleOnChainEngine<T, S, C>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    C: ScrupleClock,
{
    master_seed: Zeroizing<[u8; 64]>,
    subseed_index: Option<u32>,
    storage_key: String,
    had_existing_vault: bool,
    initial_discovery_done: bool,
    state: OnChainWalletState,
    transport: Arc<T>,
    storage: Arc<S>,
    clock: Arc<C>,
}

/// Validate an Electrum HTTP/HTTPS JSON-RPC endpoint URL (`https://` on public hosts, or
/// `http://` strictly for loopback / `.onion`). Rejects embedded credentials and RFC1918/private
/// HTTPS hosts on mainnet.
pub fn validate_electrum_url(url: &str, _network: Network) -> ScrupleResult<String> {
    let trimmed = url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(ScrupleError::InvalidArgument(
            "Electrum URL cannot be empty".into(),
        ));
    }
    let policy = crate::ecash::GatewayUrlPolicy {
        allow_loopback_http: true,
        allow_onion_http: true,
    };
    crate::ecash::validate_untrusted_gateway_url(trimmed, policy)
}

impl<T, S, C> ScrupleOnChainEngine<T, S, C>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    C: ScrupleClock,
{
    /// Open or initialize the encrypted Scruple L1 on-chain wallet from a 24-word BIP-39 phrase
    /// (primary root seed, `subseed_index = None`).
    pub async fn open_from_mnemonic(
        mnemonic_24: &str,
        network: Network,
        storage_key: impl Into<String>,
        electrum_url: Option<&str>,
        transport: Arc<T>,
        storage: Arc<S>,
        clock: Arc<C>,
    ) -> ScrupleResult<Self> {
        Self::open_from_mnemonic_with_subseed(
            mnemonic_24,
            None,
            network,
            storage_key,
            electrum_url,
            transport,
            storage,
            clock,
        )
        .await
    }

    /// Open or initialize the encrypted Scruple L1 on-chain wallet from a 24-word BIP-39 phrase,
    /// optionally isolating all L1 HD receive/change/multisig keys onto a deterministic SIP-0003
    /// (`scruple-subseed-v1`) child slot `subseed_index >= 1`.
    #[allow(clippy::too_many_arguments)]
    pub async fn open_from_mnemonic_with_subseed(
        mnemonic_24: &str,
        subseed_index: Option<u32>,
        network: Network,
        storage_key: impl Into<String>,
        electrum_url: Option<&str>,
        transport: Arc<T>,
        storage: Arc<S>,
        clock: Arc<C>,
    ) -> ScrupleResult<Self> {
        let parsed = parse_mnemonic_24(mnemonic_24)
            .map_err(|e| ScrupleError::InvalidArgument(format!("invalid 24-word mnemonic: {e}")))?;
        let root_seed = mnemonic_to_master_seed(&parsed, "");
        let active_seed = match subseed_index {
            Some(idx) => derive_sip0003_sub_seed(&root_seed, idx)?,
            None => root_seed,
        };
        Self::open_from_seed_material(
            active_seed,
            subseed_index,
            network,
            storage_key,
            electrum_url,
            transport,
            storage,
            clock,
        )
        .await
    }

    /// Open or initialize an isolated SIP-0003 sub-seed L1 on-chain engine directly from a
    /// portable 105-character `xslsubA...` envelope (deriving all L1 HD keys strictly from
    /// the decoded 64-byte `sub_seed`, never touching any root mnemonic).
    pub async fn open_from_sub_seed_token(
        subseed_token: &str,
        network: Network,
        storage_key: impl Into<String>,
        electrum_url: Option<&str>,
        transport: Arc<T>,
        storage: Arc<S>,
        clock: Arc<C>,
    ) -> ScrupleResult<Self> {
        let (subseed_index, sub_seed) = decode_sip0003_sub_seed_token(subseed_token)?;
        Self::open_from_seed_material(
            sub_seed,
            Some(subseed_index),
            network,
            storage_key,
            electrum_url,
            transport,
            storage,
            clock,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn open_from_seed_material(
        master_seed: Zeroizing<[u8; 64]>,
        subseed_index: Option<u32>,
        network: Network,
        storage_key: impl Into<String>,
        electrum_url: Option<&str>,
        transport: Arc<T>,
        storage: Arc<S>,
        clock: Arc<C>,
    ) -> ScrupleResult<Self> {
        if let Some(0) = subseed_index {
            return Err(ScrupleError::InvalidArgument(
                "SIP-0003 subseed_index must be >= 1".into(),
            ));
        }
        let storage_key = storage_key.into();

        let validated_override = match electrum_url.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => validate_electrum_url(raw, network).ok(),
            None => None,
        };

        let (mut state, had_existing_vault) = match load_json_with_backup::<OnChainWalletState, _>(
            storage.as_ref(),
            &storage_key,
            &master_seed,
            ONCHAIN_STORAGE_DOMAIN,
        )
        .await?
        {
            Some(loaded) => {
                if loaded.network != network {
                    return Err(ScrupleError::NetworkMismatch {
                        expected: network.to_string(),
                        actual: loaded.network.to_string(),
                    });
                }
                if loaded.subseed_index != subseed_index {
                    return Err(ScrupleError::InvalidArgument(format!(
                        "L1 vault SIP-0003 subseed_index mismatch: stored {:?}, requested {:?}",
                        loaded.subseed_index, subseed_index
                    )));
                }
                (loaded, true)
            }
            None => {
                let mut fresh = OnChainWalletState::new(
                    network,
                    validated_override
                        .as_deref()
                        .unwrap_or(DEFAULT_ELECTRUM_URL),
                );
                fresh.subseed_index = subseed_index;
                (fresh, false)
            }
        };
        if let Some(url) = validated_override {
            state.electrum_url = url;
        } else if validate_electrum_url(&state.electrum_url, network).is_err() {
            state.electrum_url = DEFAULT_ELECTRUM_URL.to_string();
        }

        let mut engine = Self {
            master_seed,
            subseed_index,
            storage_key,
            had_existing_vault,
            initial_discovery_done: false,
            state,
            transport,
            storage,
            clock,
        };
        // Ensure initial receive (0) and change (1) addresses are cached immediately.
        engine.ensure_address_derived(engine.state.next_receive_index);
        engine.ensure_address_derived(engine.state.next_change_index);
        Ok(engine)
    }

    /// Returns `true` when this L1 engine runs on an isolated SIP-0003 child sub-seed (`>= 1`).
    pub fn is_sub_seed(&self) -> bool {
        self.subseed_index.is_some()
    }

    /// Returns the SIP-0003 child slot index (`Some(idx >= 1)`) or `None` for primary root wallets.
    pub fn subseed_index(&self) -> Option<u32> {
        self.subseed_index
    }

    /// Returns the encrypted vault storage key backing this L1 engine.
    pub fn storage_key(&self) -> &str {
        &self.storage_key
    }

    pub fn had_existing_vault(&self) -> bool {
        self.had_existing_vault
    }

    /// Reload encrypted L1 state from storage (for Web WASM multi-tab reload-before-mutate).
    pub async fn reload_from_storage(&mut self) -> ScrupleResult<bool> {
        let Some(loaded) = load_json_with_backup::<OnChainWalletState, _>(
            self.storage.as_ref(),
            &self.storage_key,
            &self.master_seed,
            ONCHAIN_STORAGE_DOMAIN,
        )
        .await?
        else {
            return Ok(false);
        };
        if loaded.network != self.state.network {
            return Err(ScrupleError::NetworkMismatch {
                expected: self.state.network.to_string(),
                actual: loaded.network.to_string(),
            });
        }
        if loaded.subseed_index != self.subseed_index {
            return Err(ScrupleError::InvalidArgument(format!(
                "reloaded L1 vault SIP-0003 subseed_index mismatch: stored {:?}, active {:?}",
                loaded.subseed_index, self.subseed_index
            )));
        }
        self.state = loaded;
        self.had_existing_vault = true;
        self.ensure_address_derived(self.state.next_receive_index);
        self.ensure_address_derived(self.state.next_change_index);
        Ok(true)
    }

    /// Return `(next_receive_index, next_change_index)` high-water marks for NIP-78 sync.
    pub fn l1_index_hwms(&self) -> (u32, u32) {
        (self.state.next_receive_index, self.state.next_change_index)
    }

    /// Advance `next_receive_index` (even) and `next_change_index` (odd) monotonically to at
    /// least `(min_receive, min_change)` so multi-device wallets never reuse SQIsign addresses.
    pub async fn apply_index_hwms(
        &mut self,
        min_receive: u32,
        min_change: u32,
    ) -> ScrupleResult<bool> {
        let norm_recv = if min_receive.is_multiple_of(2) {
            min_receive
        } else {
            min_receive.saturating_add(1)
        };
        let norm_chg = if min_change == 0 {
            1
        } else if min_change % 2 == 1 {
            min_change
        } else {
            min_change.saturating_add(1)
        };
        let mut changed = false;
        if self.state.next_receive_index < norm_recv {
            self.state.next_receive_index = norm_recv;
            self.ensure_address_derived(norm_recv);
            changed = true;
        }
        if self.state.next_change_index < norm_chg {
            self.state.next_change_index = norm_chg;
            self.ensure_address_derived(norm_chg);
            changed = true;
        }
        if changed {
            self.save().await?;
        }
        Ok(changed)
    }

    pub fn state(&self) -> &OnChainWalletState {
        &self.state
    }

    pub fn network(&self) -> Network {
        self.state.network
    }

    pub fn electrum_url(&self) -> &str {
        &self.state.electrum_url
    }

    pub async fn set_electrum_url(&mut self, url: &str) -> ScrupleResult<()> {
        let canonical = validate_electrum_url(url, self.state.network)?;
        self.state.electrum_url = canonical;
        self.save().await
    }

    pub async fn save(&self) -> ScrupleResult<()> {
        let blob = seal_json(&self.master_seed, ONCHAIN_STORAGE_DOMAIN, &self.state)?;
        self.storage.save_blob(&self.storage_key, &blob).await
    }

    fn electrum(&self) -> ElectrumClient<T> {
        let client = ElectrumClient::new(
            self.state.electrum_url.clone(),
            Some(self.state.network),
            Arc::clone(&self.transport),
        );
        if let Some(sz) = self.state.chain_tip.as_ref().and_then(|t| t.max_batch_size) {
            client.set_max_batch_size(sz);
        }
        client
    }

    fn ensure_address_derived(&mut self, index: u32) -> DerivedL1Address {
        if let Some(existing) = self.state.derived_addresses.get(&index) {
            return existing.clone();
        }
        let (meta, _, _, _) = derive_l1_keypair(&self.master_seed, self.state.network, index);
        self.state.derived_addresses.insert(index, meta.clone());
        meta
    }

    /// Return the current active external receive address (without advancing the index).
    pub fn current_receive_address(&mut self) -> DerivedL1Address {
        let idx = self.state.next_receive_index;
        self.ensure_address_derived(idx)
    }

    /// Allocate and persist a fresh external receive address (advancing `next_receive_index` by 2).
    pub async fn allocate_receive_address(&mut self) -> ScrupleResult<DerivedL1Address> {
        let idx = self.state.next_receive_index;
        let addr = self.ensure_address_derived(idx);
        self.state.next_receive_index = idx
            .checked_add(2)
            .ok_or_else(|| ScrupleError::InvalidArgument("HD receive index overflow".into()))?;
        self.ensure_address_derived(self.state.next_receive_index);
        self.save().await?;
        Ok(addr)
    }

    fn allocate_change_address(&mut self) -> ScrupleResult<DerivedL1Address> {
        let idx = self.state.next_change_index;
        let addr = self.ensure_address_derived(idx);
        self.state.next_change_index = idx
            .checked_add(2)
            .ok_or_else(|| ScrupleError::InvalidArgument("HD change index overflow".into()))?;
        self.ensure_address_derived(self.state.next_change_index);
        Ok(addr)
    }

    /// Compute aggregated spendable, immature, frozen, and pending balances.
    pub fn balances(&self) -> L1BalanceSummary {
        let mut summary = L1BalanceSummary {
            utxo_count: self.state.utxos.len(),
            ..Default::default()
        };
        for u in &self.state.utxos {
            if u.spent_in_mempool {
                summary.unconfirmed_outgoing_grains = summary
                    .unconfirmed_outgoing_grains
                    .saturating_add(u.amount_grains);
                continue;
            }
            if !u.mature {
                summary.confirmed_immature_grains = summary
                    .confirmed_immature_grains
                    .saturating_add(u.amount_grains);
                continue;
            }
            summary.confirmed_mature_grains = summary
                .confirmed_mature_grains
                .saturating_add(u.amount_grains);
            if self.state.frozen_outpoints.contains(&outpoint_key(&u.outpoint)) {
                summary.frozen_grains = summary.frozen_grains.saturating_add(u.amount_grains);
            } else {
                summary.spendable_grains =
                    summary.spendable_grains.saturating_add(u.amount_grains);
            }
        }
        summary.total_grains = summary
            .confirmed_mature_grains
            .saturating_add(summary.confirmed_immature_grains);
        summary
    }

    /// Freeze or unfreeze an individual UTXO outpoint (`"height:tx_index:out_index"`).
    pub async fn set_utxo_frozen(&mut self, op_key: &str, frozen: bool) -> ScrupleResult<()> {
        if frozen {
            self.state.frozen_outpoints.insert(op_key.to_string());
        } else {
            self.state.frozen_outpoints.remove(op_key);
        }
        self.save().await
    }

    /// Set or clear a human-readable label on an individual UTXO outpoint.
    pub async fn set_utxo_label(&mut self, op_key: &str, label: &str) -> ScrupleResult<()> {
        let trimmed = label.trim();
        if trimmed.is_empty() {
            self.state.utxo_labels.remove(op_key);
        } else {
            self.state
                .utxo_labels
                .insert(op_key.to_string(), trimmed.chars().take(64).collect());
        }
        self.save().await
    }

    /// Roll back `next_receive_index` when an allocated receive address was never used
    /// (e.g., an eCash melt failed before submission, `P1-4`).
    pub async fn rollback_unspent_receive_index(&mut self, allocated_index: u32) -> ScrupleResult<()> {
        if allocated_index.is_multiple_of(2)
            && self.state.next_receive_index == allocated_index.saturating_add(2)
        {
            self.state.next_receive_index = allocated_index;
            self.save().await?;
        }
        Ok(())
    }

    /// Set or clear an inline human-readable label on an L1 receive/change address (`P3-4`).
    pub async fn set_address_label(&mut self, address: &str, label: &str) -> ScrupleResult<()> {
        let key = address.trim().to_ascii_lowercase();
        if key.is_empty() {
            return Ok(());
        }
        let trimmed = label.trim();
        if trimmed.is_empty() {
            self.state.address_labels.remove(&key);
        } else {
            self.state
                .address_labels
                .insert(key, trimmed.chars().take(64).collect());
        }
        self.save().await
    }

    /// Escape hatch: mark a stale or evicted unconfirmed `pending_outgoing` transaction
    /// `AbandonedLocally` and unlock its `spent_in_mempool` UTXOs (`P1-3`).
    /// On-chain confirmation ALWAYS overrides `AbandonedLocally` on the next sync.
    pub async fn clear_stale_pending(&mut self, txid: &str) -> ScrupleResult<bool> {
        let norm = txid.trim().to_ascii_lowercase();
        let Some(rec) = self.state.pending_outgoing.get_mut(&norm) else {
            return Ok(false);
        };
        if !rec.status.locks_inputs() {
            return Ok(false);
        }
        rec.status = PendingTxStatus::AbandonedLocally;
        let still_locked: BTreeSet<String> = self
            .state
            .pending_outgoing
            .values()
            .filter(|tx| tx.status.locks_inputs())
            .flat_map(|tx| tx.inputs.iter().map(|u| outpoint_key(&u.outpoint)))
            .collect();
        for u in &mut self.state.utxos {
            if !still_locked.contains(&outpoint_key(&u.outpoint)) {
                u.spent_in_mempool = false;
            }
        }
        self.save().await?;
        Ok(true)
    }

    /// Escape hatch: release ALL locally stuck unconfirmed pending UTXO locks (`P1-3`).
    pub async fn clear_all_stale_pending(&mut self) -> ScrupleResult<usize> {
        let mut count = 0usize;
        for rec in self.state.pending_outgoing.values_mut() {
            if rec.status.locks_inputs() {
                rec.status = PendingTxStatus::AbandonedLocally;
                count += 1;
            }
        }
        if count > 0 {
            for u in &mut self.state.utxos {
                u.spent_in_mempool = false;
            }
            self.save().await?;
        }
        Ok(count)
    }

    /// Return all active derived address hashes (hex) for Electrum WS push subscriptions.
    pub fn active_addr_hashes(&self) -> Vec<String> {
        self.prioritized_ws_addr_hashes(usize::MAX)
    }

    /// Prioritize UTXO-bearing addresses first, then latest gap-20 receive & change addresses,
    /// then any remaining derived addresses (deduplicated, up to `limit`) (`P1-2`).
    pub fn prioritized_ws_addr_hashes(&self, limit: usize) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        let mut push_unique = |h: &str| -> bool {
            let norm = h.to_ascii_lowercase();
            if !norm.is_empty() && seen.insert(norm.clone()) && out.len() < limit {
                out.push(norm);
            }
            out.len() >= limit
        };

        // 1. All addresses currently holding UTXOs (highest priority — any spend/receive matters).
        for u in &self.state.utxos {
            if push_unique(&u.addr_hash_hex) {
                return out;
            }
        }
        // 2. Active receive + change frontier and lookback gap-20 window.
        let mut frontier_indices: Vec<u32> = Vec::new();
        let rx_cur = self.state.next_receive_index;
        let chg_cur = self.state.next_change_index;
        for step in 0..HD_GAP_LIMIT {
            let off = step.saturating_mul(2);
            if let Some(i) = rx_cur.checked_sub(off) {
                frontier_indices.push(i);
            }
            if let Some(i) = chg_cur.checked_sub(off) {
                frontier_indices.push(i);
            }
            frontier_indices.push(rx_cur.saturating_add(off));
            frontier_indices.push(chg_cur.saturating_add(off));
        }
        for idx in frontier_indices {
            if let Some(meta) = self.state.derived_addresses.get(&idx)
                && push_unique(&meta.addr_hash_hex)
            {
                return out;
            }
        }
        // 3. Any remaining derived addresses (newest first).
        for meta in self.state.derived_addresses.values().rev() {
            if push_unique(&meta.addr_hash_hex) {
                break;
            }
        }
        out
    }

    /// Run a full gap-20 HD discovery sync against `scruple-electrum`.
    pub async fn sync(&mut self) -> ScrupleResult<L1BalanceSummary> {
        self.sync_incremental(None).await
    }

    /// Run an incremental or full sync against `scruple-electrum` (`P1-2`, `P1-3`, `P1-4`):
    /// - When `changed_addr_hashes` is `Some(changed)` AND initial discovery already ran AND
    ///   chain tip hash didn't change, skips full gap-20 scanning and only refreshes changed
    ///   addresses' UTXOs (merging cleanly with cached UTXOs).
    /// - Reconciles `pending_outgoing` height-aware so lagging/reorging indexers never unlock
    ///   UTXOs whose creation height exceeds `tip_height`, while on-chain confirmations always
    ///   override `AbandonedLocally`.
    pub async fn sync_incremental(
        &mut self,
        changed_addr_hashes: Option<&[String]>,
    ) -> ScrupleResult<L1BalanceSummary> {
        let client = self.electrum();
        let tip = client.get_chain_info().await?;
        let tip_height = tip.height;
        let tip_hash_changed = tip.best_block_hash != self.state.verified_tip_hash;
        self.state.verified_tip_hash = tip.best_block_hash.clone();
        self.state.chain_tip = Some(tip);

        let changed_set: Option<BTreeSet<String>> = changed_addr_hashes.map(|list| {
            list.iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        });

        let needs_discovery = !self.initial_discovery_done
            || changed_set.is_none()
            || tip_hash_changed
            || changed_set.as_ref().is_some_and(|set| {
                self.state
                    .derived_addresses
                    .get(&self.state.next_receive_index)
                    .is_some_and(|a| set.contains(&a.addr_hash_hex.to_ascii_lowercase()))
                    || self
                        .state
                        .derived_addresses
                        .get(&self.state.next_change_index)
                        .is_some_and(|a| set.contains(&a.addr_hash_hex.to_ascii_lowercase()))
            });

        if needs_discovery {
            let max_receive_used = self.discover_chain(&client, false).await?;
            let max_change_used = self.discover_chain(&client, true).await?;

            if let Some(last_rx) = max_receive_used {
                let candidate = last_rx.saturating_add(2);
                if candidate > self.state.next_receive_index {
                    self.state.next_receive_index = candidate;
                }
            }
            if let Some(last_chg) = max_change_used {
                let candidate = last_chg.saturating_add(2);
                if candidate > self.state.next_change_index {
                    self.state.next_change_index = candidate;
                }
            }
            self.ensure_address_derived(self.state.next_receive_index);
            self.ensure_address_derived(self.state.next_change_index);
            self.initial_discovery_done = true;
        }

        let all_addrs: Vec<(String, u32)> = self
            .state
            .derived_addresses
            .values()
            .map(|a| (a.addr_hash_hex.clone(), a.index))
            .collect();
        let all_hashes: Vec<String> = all_addrs.iter().map(|(h, _)| h.clone()).collect();

        // Incremental UTXO fetch when WS tells us the exact changed address(es) on same tip!
        let mut utxos = if !needs_discovery
            && let Some(ref changed) = changed_set
            && !changed.is_empty()
        {
            let target_addrs: Vec<(String, u32)> = all_addrs
                .iter()
                .filter(|(h, _)| changed.contains(&h.to_ascii_lowercase()))
                .cloned()
                .collect();
            let refreshed = client.get_utxos(&target_addrs).await?;
            let mut merged: Vec<SpendableUtxo> = self
                .state
                .utxos
                .iter()
                .filter(|u| !changed.contains(&u.addr_hash_hex.to_ascii_lowercase()))
                .cloned()
                .collect();
            merged.extend(refreshed);
            merged
        } else {
            client.get_utxos(&all_addrs).await?
        };
        let history = client.get_address_history(&all_hashes, 200, 0).await?;
        let all_dsproofs = client.get_double_spend_proofs().await.unwrap_or_default();
        let fee_presets = client
            .get_fee_presets(
                self.min_fee_rate(),
                self.state
                    .chain_tip
                    .as_ref()
                    .and_then(|t| t.mempool_count)
                    .unwrap_or(0) as usize,
            )
            .await;

        let now = self.clock.now_secs();
        let live_keys: BTreeSet<String> = utxos.iter().map(|u| outpoint_key(&u.outpoint)).collect();
        let confirmed_txids: BTreeSet<&str> = history
            .iter()
            .filter(|h| h.confirmed)
            .map(|h| h.txid.as_str())
            .collect();

        // Height-aware pending outgoing reconciliation (`P1-3`):
        // 1. Confirmed on-chain -> ALWAYS prune (overrides `AbandonedLocally`).
        // 2. If `tip_height > 0` and ANY input has `outpoint.height > tip_height` (indexer
        //    behind/reorging), preserve pending tx & locks untouched!
        // 3. `AbandonedLocally` entries stay unlocked unless confirmed on-chain.
        // 4. Active `Mempool` entries: prune if any input disappeared (spent on-chain/RBF)
        //    or absent from mempool for >= 2 syncs and >= 120s.
        let pending_ids: Vec<String> = self.state.pending_outgoing.keys().cloned().collect();
        let mut to_remove: Vec<String> = Vec::new();
        for txid in pending_ids {
            if confirmed_txids.contains(txid.as_str()) {
                to_remove.push(txid);
                continue;
            }
            let Some(pending) = self.state.pending_outgoing.get(&txid).cloned() else {
                continue;
            };
            if pending.status == PendingTxStatus::AbandonedLocally {
                if let Ok(Some(vtx)) = client.get_transaction_verbose(&txid).await
                    && vtx.confirmations > 0
                {
                    to_remove.push(txid);
                }
                continue;
            }
            if !pending.status.locks_inputs() {
                to_remove.push(txid);
                continue;
            }
            let indexer_behind_inputs = tip_height > 0
                && pending
                    .inputs
                    .iter()
                    .any(|inp| inp.outpoint.height > tip_height);
            if indexer_behind_inputs {
                continue;
            }
            let any_input_gone = pending
                .inputs
                .iter()
                .any(|inp| !live_keys.contains(&outpoint_key(&inp.outpoint)));
            if any_input_gone {
                to_remove.push(txid);
                continue;
            }
            match client.get_transaction_verbose(&txid).await {
                Ok(Some(vtx)) if vtx.confirmations > 0 => {
                    to_remove.push(txid);
                }
                Ok(Some(_)) => {
                    if let Some(p) = self.state.pending_outgoing.get_mut(&txid) {
                        p.missing_mempool_syncs = 0;
                    }
                }
                Ok(None) => {
                    let age = now.saturating_sub(pending.created_at_secs);
                    let next_miss = pending.missing_mempool_syncs.saturating_add(1);
                    if next_miss >= 2 && age >= 120 {
                        to_remove.push(txid);
                    } else if let Some(p) = self.state.pending_outgoing.get_mut(&txid) {
                        p.missing_mempool_syncs = next_miss;
                    }
                }
                Err(_) => {
                    // Transient transport error: keep lock conservatively.
                }
            }
        }
        for txid in to_remove {
            self.state.pending_outgoing.remove(&txid);
        }

        // Scope DSProofs strictly to THIS wallet's addresses, UTXOs, history, or pending sends
        // so unrelated network double-spends never trigger false alarms on the user's wallet.
        let wallet_addr_set: BTreeSet<String> = self
            .state
            .derived_addresses
            .values()
            .flat_map(|a| {
                [
                    a.addr_hash_hex.to_ascii_lowercase(),
                    a.address.to_ascii_lowercase(),
                ]
            })
            .collect();
        let wallet_txid_set: BTreeSet<String> = history
            .iter()
            .map(|h| h.txid.to_ascii_lowercase())
            .chain(self.state.pending_outgoing.keys().cloned())
            .collect();
        let wallet_dsproofs: Vec<DoubleSpendProofSummary> = all_dsproofs
            .iter()
            .filter(|dsp| {
                wallet_txid_set.contains(&dsp.original_txid)
                    || dsp
                        .conflicting_txid
                        .as_ref()
                        .is_some_and(|c| wallet_txid_set.contains(c))
                    || live_keys.contains(&outpoint_key(&dsp.outpoint))
                    || dsp
                        .affected_addresses
                        .iter()
                        .any(|addr| wallet_addr_set.contains(addr))
            })
            .cloned()
            .collect();

        // Prune frozen_outpoints and labels that are no longer in the UTXO set.
        self.state
            .frozen_outpoints
            .retain(|k| live_keys.contains(k));
        self.state.utxo_labels.retain(|k, _| live_keys.contains(k));

        // Preserve local `spent_in_mempool` flags for inputs referenced by active `Mempool`
        // `pending_outgoing` transactions (NOT `AbandonedLocally`).
        let pending_spent_keys: BTreeSet<String> = self
            .state
            .pending_outgoing
            .values()
            .filter(|tx| tx.status.locks_inputs())
            .flat_map(|tx| tx.inputs.iter().map(|u| outpoint_key(&u.outpoint)))
            .collect();
        for u in &mut utxos {
            if pending_spent_keys.contains(&outpoint_key(&u.outpoint)) {
                u.spent_in_mempool = true;
            }
        }

        self.state.utxos = utxos;
        self.state.history = history;
        self.state.network_dsproof_count = all_dsproofs.len();
        self.state.dsproofs = wallet_dsproofs;
        self.state.fee_presets = fee_presets;
        self.state.last_sync_secs = now;
        self.save().await?;

        Ok(self.balances())
    }

    async fn discover_chain(
        &mut self,
        client: &ElectrumClient<T>,
        is_change: bool,
    ) -> ScrupleResult<Option<u32>> {
        let start = if is_change { 1u32 } else { 0u32 };
        let current_next = if is_change {
            self.state.next_change_index
        } else {
            self.state.next_receive_index
        };
        let mut cursor = start;
        let mut highest_seen: Option<u32> = None;
        let mut consecutive_empty = 0u32;

        loop {
            let mut batch_hashes = Vec::with_capacity(HD_GAP_LIMIT as usize);
            let mut batch_indices = Vec::with_capacity(HD_GAP_LIMIT as usize);
            for _ in 0..HD_GAP_LIMIT {
                let meta = self.ensure_address_derived(cursor);
                batch_hashes.push(meta.addr_hash_hex);
                batch_indices.push(cursor);
                cursor = cursor.saturating_add(2);
            }
            let seen_set: BTreeSet<String> = client
                .get_seen_addresses(&batch_hashes)
                .await?
                .into_iter()
                .collect();

            for (idx, hash) in batch_indices.iter().zip(batch_hashes.iter()) {
                if seen_set.contains(hash) {
                    highest_seen = Some(*idx);
                    consecutive_empty = 0;
                } else {
                    consecutive_empty += 1;
                }
            }

            if consecutive_empty >= HD_GAP_LIMIT && cursor > current_next {
                break;
            }
            if cursor > 4_000 {
                break;
            }
        }
        Ok(highest_seen)
    }

    fn dust_floor(&self) -> u64 {
        const MAX_DUST_FLOOR_GRAINS: u64 = 100_000;
        self.state
            .chain_tip
            .as_ref()
            .map(|t| t.dust_floor)
            .unwrap_or(L1_DUST_FLOOR_GRAINS)
            .clamp(L1_DUST_FLOOR_GRAINS, MAX_DUST_FLOOR_GRAINS)
    }

    fn min_fee_rate(&self) -> u64 {
        const MAX_MIN_FEE_RATE_PER_BYTE: u64 = 10_000;
        self.state
            .chain_tip
            .as_ref()
            .map(|t| t.min_relay_fee_per_byte)
            .unwrap_or(MIN_RELAY_FEE_PER_BYTE)
            .clamp(MIN_RELAY_FEE_PER_BYTE, MAX_MIN_FEE_RATE_PER_BYTE)
    }

    /// Offline dry-run coin selection check used before requesting bridge mint quotes (`P1-4`).
    pub fn dry_run_select_send(
        &self,
        amount_grains: u64,
        fee_rate_override: Option<u64>,
    ) -> ScrupleResult<CoinSelectionResult> {
        let fee_rate = fee_rate_override
            .unwrap_or(self.state.fee_presets.normal)
            .max(self.min_fee_rate());
        select_coins(
            &self.state.utxos,
            &self.state.frozen_outpoints,
            &[amount_grains],
            fee_rate,
            self.dust_floor(),
        )
    }

    /// Estimate fee & byte size for sending `amount_grains` (or `None` for send-max).
    pub async fn estimate_send_fee(
        &self,
        amount_grains: Option<u64>,
        fee_rate_override: Option<u64>,
    ) -> ScrupleResult<L1FeeEstimate> {
        self.estimate_send_fee_with_control(amount_grains, fee_rate_override, None)
            .await
    }

    /// Estimate fee & byte size with optional manual coin control (`selected_outpoints`).
    /// For Send Max (`amount_grains == None`), automatically falls back to `select_max_fitting_coins`
    /// when the UTXO set exceeds `MAX_TX_SIZE` and surfaces `skipped_utxo_count`.
    pub async fn estimate_send_fee_with_control(
        &self,
        amount_grains: Option<u64>,
        fee_rate_override: Option<u64>,
        selected_outpoints: Option<&[String]>,
    ) -> ScrupleResult<L1FeeEstimate> {
        let client = self.electrum();
        let fee_rate = match fee_rate_override {
            Some(r) => r.max(self.min_fee_rate()),
            None => client
                .estimate_fee_rate(1)
                .await
                .unwrap_or_else(|_| self.min_fee_rate()),
        };
        let dust = self.dust_floor();
        let (sel, skipped_utxo_count) = match amount_grains {
            Some(amt) => (
                select_coins_with_control(
                    &self.state.utxos,
                    &self.state.frozen_outpoints,
                    selected_outpoints,
                    &[amt],
                    fee_rate,
                    dust,
                )?,
                0usize,
            ),
            None => {
                if let Some(ops) = selected_outpoints {
                    let wanted: BTreeSet<String> = ops.iter().map(|s| s.trim().to_string()).collect();
                    let subset: Vec<SpendableUtxo> = self
                        .state
                        .utxos
                        .iter()
                        .filter(|u| wanted.contains(&outpoint_key(&u.outpoint)))
                        .cloned()
                        .collect();
                    (
                        select_coins_send_max(&subset, &self.state.frozen_outpoints, fee_rate, dust)?,
                        0usize,
                    )
                } else {
                    let MaxFittingSelection {
                        selection,
                        skipped_utxo_count,
                    } = select_max_fitting_coins(
                        &self.state.utxos,
                        &self.state.frozen_outpoints,
                        fee_rate,
                        dust,
                    )?;
                    (selection, skipped_utxo_count)
                }
            }
        };
        Ok(L1FeeEstimate {
            fee_grains: sel.fee_grains,
            fee_rate_per_byte: fee_rate,
            estimated_bytes: sel.estimated_bytes,
            input_count: sel.selected.len(),
            change_grains: sel.change_grains,
            sendable_amount_grains: sel.total_output,
            dust_absorbed_grains: sel.dust_absorbed_grains,
            skipped_utxo_count,
        })
    }

    /// Build, sign, broadcast, and persist a Scruple L1 payment to `recipient_address`.
    pub async fn send(
        &mut self,
        recipient_address: &str,
        amount_grains: u64,
        fee_rate_override: Option<u64>,
    ) -> ScrupleResult<OnChainSendResult> {
        self.send_with_options(recipient_address, amount_grains, fee_rate_override, false)
            .await
    }

    /// Sweep all mature, unfrozen L1 UTXOs (or the largest economical batch fitting within
    /// `MAX_TX_SIZE` / `MAX_TX_IO` when >~375 unique-address UTXOs exist) to `recipient_address`.
    pub async fn send_max(
        &mut self,
        recipient_address: &str,
        fee_rate_override: Option<u64>,
    ) -> ScrupleResult<OnChainSendResult> {
        let (res, _skipped) = self
            .send_max_fitting(recipient_address, fee_rate_override, None, false)
            .await?;
        Ok(res)
    }

    /// Partial Send Max (`--fit-max`, `P1-4`): sweeps the maximum economical batch of mature
    /// unfrozen UTXOs (or explicit `selected_outpoints`) within `MAX_TX_SIZE`, returning
    /// `(OnChainSendResult, skipped_utxo_count)`.
    pub async fn send_max_fitting(
        &mut self,
        recipient_address: &str,
        fee_rate_override: Option<u64>,
        selected_outpoints: Option<&[String]>,
        fast_fluff: bool,
    ) -> ScrupleResult<(OnChainSendResult, usize)> {
        let (dst_ver, dst_hash) = parse_bech32m_for_network(recipient_address, self.state.network)?;
        let client = self.electrum();
        let fee_rate = match fee_rate_override {
            Some(r) => r.max(self.min_fee_rate()),
            None => client
                .estimate_fee_rate(1)
                .await
                .unwrap_or_else(|_| self.min_fee_rate()),
        };
        let dust = self.dust_floor();
        let (sel, skipped) = if let Some(ops) = selected_outpoints {
            let wanted: BTreeSet<String> = ops.iter().map(|s| s.trim().to_string()).collect();
            let subset: Vec<SpendableUtxo> = self
                .state
                .utxos
                .iter()
                .filter(|u| wanted.contains(&outpoint_key(&u.outpoint)))
                .cloned()
                .collect();
            (
                select_coins_send_max(&subset, &self.state.frozen_outpoints, fee_rate, dust)?,
                0usize,
            )
        } else {
            let fit = select_max_fitting_coins(
                &self.state.utxos,
                &self.state.frozen_outpoints,
                fee_rate,
                dust,
            )?;
            (fit.selection, fit.skipped_utxo_count)
        };
        let res = self
            .sign_and_broadcast_selection(
                vec![(dst_ver, dst_hash, sel.total_output, recipient_address.to_string())],
                sel,
                fast_fluff,
            )
            .await?;
        Ok((res, skipped))
    }

    /// Send L1 Scruple to one recipient with explicit `fast_fluff` instant-0-conf option.
    pub async fn send_with_options(
        &mut self,
        recipient_address: &str,
        amount_grains: u64,
        fee_rate_override: Option<u64>,
        fast_fluff: bool,
    ) -> ScrupleResult<OnChainSendResult> {
        self.send_with_coin_control(
            recipient_address,
            amount_grains,
            fee_rate_override,
            fast_fluff,
            None,
        )
        .await
    }

    /// Send L1 Scruple to one recipient with optional explicit coin control (`selected_outpoints`).
    pub async fn send_with_coin_control(
        &mut self,
        recipient_address: &str,
        amount_grains: u64,
        fee_rate_override: Option<u64>,
        fast_fluff: bool,
        selected_outpoints: Option<&[String]>,
    ) -> ScrupleResult<OnChainSendResult> {
        let (dst_ver, dst_hash) = parse_bech32m_for_network(recipient_address, self.state.network)?;
        let fee_rate = match fee_rate_override {
            Some(r) => r.max(self.min_fee_rate()),
            None => self
                .electrum()
                .estimate_fee_rate(2)
                .await
                .unwrap_or_else(|_| self.min_fee_rate()),
        };
        let dust = self.dust_floor();
        let sel = select_coins_with_control(
            &self.state.utxos,
            &self.state.frozen_outpoints,
            selected_outpoints,
            &[amount_grains],
            fee_rate,
            dust,
        )?;
        self.sign_and_broadcast_selection(
            vec![(dst_ver, dst_hash, sel.total_output, recipient_address.to_string())],
            sel,
            fast_fluff,
        )
        .await
    }

    /// Multi-recipient L1 batch send (up to `MAX_STANDARD_TX_OUTPUTS` = 64 outputs).
    pub async fn send_batch(
        &mut self,
        recipients: &[(String, u64)],
        fee_rate_override: Option<u64>,
        fast_fluff: bool,
    ) -> ScrupleResult<OnChainSendResult> {
        if recipients.is_empty() {
            return Err(ScrupleError::InvalidArgument(
                "at least one recipient is required".into(),
            ));
        }
        let mut parsed_targets = Vec::with_capacity(recipients.len());
        let mut amounts = Vec::with_capacity(recipients.len());
        for (addr, amt) in recipients {
            let (ver, hash) = parse_bech32m_for_network(addr, self.state.network)?;
            parsed_targets.push((ver, hash, *amt, addr.clone()));
            amounts.push(*amt);
        }
        let fee_rate = match fee_rate_override {
            Some(r) => r.max(self.min_fee_rate()),
            None => self
                .electrum()
                .estimate_fee_rate(2)
                .await
                .unwrap_or_else(|_| self.min_fee_rate()),
        };
        let dust = self.dust_floor();
        let sel = select_coins(
            &self.state.utxos,
            &self.state.frozen_outpoints,
            &amounts,
            fee_rate,
            dust,
        )?;
        self.sign_and_broadcast_selection(parsed_targets, sel, fast_fluff)
            .await
    }

    async fn sign_and_broadcast_selection(
        &mut self,
        targets: Vec<(u8, Hash32, u64, String)>,
        sel: crate::onchain::coin_selection::CoinSelectionResult,
        fast_fluff: bool,
    ) -> ScrupleResult<OnChainSendResult> {
        let recipient_addresses: Vec<String> = targets.iter().map(|(_, _, _, a)| a.clone()).collect();
        let mut outputs: Vec<Output> = targets
            .into_iter()
            .map(|(ver, hash, amount, _)| Output {
                addr_version: ver,
                addr_hash: hash,
                amount,
            })
            .collect();

        let prev_change_index = self.state.next_change_index;
        let (change_hd_index, change_addr_hash_hex) = if sel.change_grains > 0 {
            let change_addr = self.allocate_change_address()?;
            let change_hash: Hash32 = hex::decode(&change_addr.addr_hash_hex)
                .map_err(|e| ScrupleError::Crypto(e.to_string()))?
                .try_into()
                .map_err(|_| ScrupleError::Crypto("invalid change addr_hash".into()))?;
            outputs.push(Output {
                addr_version: ADDR_VERSION_SQISIGN_L1,
                addr_hash: change_hash,
                amount: sel.change_grains,
            });
            (Some(change_addr.index), Some(change_addr.addr_hash_hex))
        } else {
            (None, None)
        };

        let input_specs = match self.build_input_specs(&sel.selected) {
            Ok(specs) => specs,
            Err(e) => {
                self.state.next_change_index = prev_change_index;
                return Err(e);
            }
        };
        let (tx, actual_fee) = match build_and_sign_single_sig_tx(input_specs, outputs) {
            Ok(pair) => pair,
            Err(e) => {
                self.state.next_change_index = prev_change_index;
                return Err(ScrupleError::Crypto(e));
            }
        };
        let raw_bytes = tx.to_bytes();
        if raw_bytes.len() > crate::onchain::tx::MAX_TX_SIZE {
            self.state.next_change_index = prev_change_index;
            return Err(ScrupleError::InvalidArgument(format!(
                "serialized transaction size {} exceeds MAX_TX_SIZE ({})",
                raw_bytes.len(),
                crate::onchain::tx::MAX_TX_SIZE
            )));
        }
        let min_required_fee = (raw_bytes.len() as u64).saturating_mul(self.min_fee_rate());
        if actual_fee < min_required_fee {
            self.state.next_change_index = prev_change_index;
            return Err(ScrupleError::InvalidArgument(format!(
                "signed transaction fee {actual_fee} grains is below min relay fee {min_required_fee} grains for {} bytes",
                raw_bytes.len()
            )));
        }
        let raw_tx_hex = hex::encode(&raw_bytes);
        let expected_txid = hex::encode(tx.txid());

        // Write-ahead lock: persist spent_in_mempool + pending_outgoing + next_change_index
        // BEFORE broadcasting so a crash or ambiguous transport timeout cannot trigger a double-spend.
        let spent_keys: BTreeSet<String> = sel
            .selected
            .iter()
            .map(|u| outpoint_key(&u.outpoint))
            .collect();
        let prev_spent_flags: Vec<(String, bool)> = self
            .state
            .utxos
            .iter()
            .filter(|u| spent_keys.contains(&outpoint_key(&u.outpoint)))
            .map(|u| (outpoint_key(&u.outpoint), u.spent_in_mempool))
            .collect();
        for u in &mut self.state.utxos {
            if spent_keys.contains(&outpoint_key(&u.outpoint)) {
                u.spent_in_mempool = true;
            }
        }
        self.state.pending_outgoing.insert(
            expected_txid.clone(),
            PendingBroadcastTx {
                txid: expected_txid.clone(),
                raw_tx_hex: raw_tx_hex.clone(),
                inputs: sel.selected.clone(),
                change_hd_index,
                change_addr_hash_hex: change_addr_hash_hex.clone(),
                fee_grains: actual_fee,
                created_at_secs: self.clock.now_secs(),
                missing_mempool_syncs: 0,
                fast_fluff,
                recipient_addresses: recipient_addresses.clone(),
                status: PendingTxStatus::Mempool,
            },
        );
        self.save().await?;

        let client = self.electrum();
        let broadcast_res = client.broadcast_transaction(&raw_tx_hex, fast_fluff).await;
        let broadcast = match broadcast_res {
            Ok(b) => b,
            Err(err) => {
                // Roll back ONLY on definite server rejection (-32002 / -32602 / -32006).
                // Preserve the write-ahead lock on ambiguous network/timeout errors!
                if is_definite_broadcast_rejection(&err) {
                    self.state.pending_outgoing.remove(&expected_txid);
                    let still_locked: BTreeSet<String> = self
                        .state
                        .pending_outgoing
                        .values()
                        .filter(|p| p.status.locks_inputs())
                        .flat_map(|p| p.inputs.iter().map(|i| outpoint_key(&i.outpoint)))
                        .collect();
                    for u in &mut self.state.utxos {
                        let k = outpoint_key(&u.outpoint);
                        if let Some((_, was_spent)) = prev_spent_flags.iter().find(|(pk, _)| pk == &k)
                            && !still_locked.contains(&k)
                        {
                            u.spent_in_mempool = *was_spent;
                        }
                    }
                    self.state.next_change_index = prev_change_index;
                    let _ = self.save().await;
                    return Err(err);
                }
                return Err(ScrupleError::OutcomeAmbiguous {
                    detail: format!(
                        "Broadcast status unknown for tx {expected_txid} ({err}); pending UTXO lock preserved until confirmed or cleared"
                    ),
                    recovery_ref: Some(expected_txid),
                });
            }
        };

        // Never let an untrusted Electrum server overwrite deterministic `expected_txid` (`P1-4`).
        if broadcast.txid.len() == 64 && !broadcast.txid.eq_ignore_ascii_case(&expected_txid) {
            return Err(ScrupleError::InvalidResponse(format!(
                "Electrum broadcast returned mismatched txid {} (expected canonical {expected_txid})",
                broadcast.txid
            )));
        }

        Ok(OnChainSendResult {
            txid: expected_txid,
            amount_grains: sel.total_output,
            fee_grains: actual_fee,
            change_grains: sel.change_grains,
            raw_tx_hex,
        })
    }

    fn build_input_specs(&self, utxos: &[SpendableUtxo]) -> ScrupleResult<Vec<SingleSigInputSpec>> {
        // Cache derived `(pk, Zeroizing<sk>, addr_hash)` by `hd_index` so spending multiple
        // co-located UTXOs only runs SQIsign keygen ONCE per unique HD index (`P1-4`).
        type DerivedCache = BTreeMap<u32, ([u8; scruple_cash_core::PK_LEN], Zeroizing<Vec<u8>>, Hash32)>;
        let mut cache: DerivedCache = BTreeMap::new();
        let mut specs = Vec::with_capacity(utxos.len());
        for u in utxos {
            let (pk, sk, addr_hash) = if let Some((pk, sk, h)) = cache.get(&u.hd_index) {
                (*pk, sk.clone(), *h)
            } else {
                let (_, pk, sk, h) =
                    derive_l1_keypair(&self.master_seed, self.state.network, u.hd_index);
                cache.insert(u.hd_index, (pk, sk.clone(), h));
                (pk, sk, h)
            };
            let txid_bytes: Hash32 = hex::decode(&u.txid)
                .map_err(|e| ScrupleError::Crypto(e.to_string()))?
                .try_into()
                .map_err(|_| ScrupleError::Crypto("invalid utxo txid length".into()))?;
            specs.push(SingleSigInputSpec {
                outpoint: u.outpoint,
                utxo: Utxo {
                    txid: txid_bytes,
                    output: Output {
                        addr_version: u.addr_version,
                        addr_hash,
                        amount: u.amount_grains,
                    },
                    is_coinbase: u.is_coinbase,
                },
                pubkey: pk,
                secret_key: sk,
            });
        }
        Ok(specs)
    }

    /// Execute an Ownership-Proven FSS-RBF fee bump (`blockchain.transaction.bump`) on a
    /// pending unconfirmed transaction broadcast by this wallet (`P1-3`):
    /// - **Strategy 1 (Change Shrink)**: shrinks/absorbs our own change output with a signed
    ///   `scruple-rbf-shrink-v1` proof (preserving every recipient output bit-for-bit).
    /// - **Strategy 2 (Pure FSS-RBF Top-Up)**: when the tx has no change output (e.g., Send Max)
    ///   or insufficient change, keeps ALL original outputs verbatim, attaches **0** shrink proofs,
    ///   and tops up using extra mature unfrozen confirmed UTXO(s) + optional fresh change output!
    pub async fn bump_tx_fee(
        &mut self,
        old_txid: &str,
        additional_fee_grains: u64,
    ) -> ScrupleResult<OnChainSendResult> {
        if additional_fee_grains == 0 {
            return Err(ScrupleError::InvalidArgument(
                "additional RBF fee must be > 0 grains".into(),
            ));
        }
        let norm_id = old_txid.trim().to_ascii_lowercase();
        let pending = self
            .state
            .pending_outgoing
            .get(&norm_id)
            .cloned()
            .ok_or_else(|| {
                ScrupleError::InvalidArgument(format!(
                    "transaction {norm_id} is not tracked as a pending unconfirmed send"
                ))
            })?;
        let old_bytes = hex::decode(&pending.raw_tx_hex)
            .map_err(|e| ScrupleError::Crypto(format!("decode pending raw tx: {e}")))?;
        let old_tx = Transaction::from_bytes(&old_bytes).map_err(ScrupleError::Crypto)?;
        let old_size = old_bytes.len().max(1);
        let old_fee = pending.fee_grains;
        let min_relay = self.min_fee_rate();
        let dust = self.dust_floor();
        let target_fee_rate = old_fee
            .saturating_add(additional_fee_grains)
            .div_ceil(old_size as u64)
            .max(min_relay);

        // Try Strategy 1 first when we own a change output large enough to absorb the bump.
        let strategy1_result = if let Some(change_idx) = pending.change_hd_index {
            let (_, chg_pk, chg_sk, chg_hash) =
                derive_l1_keypair(&self.master_seed, self.state.network, change_idx);
            let input_specs = self.build_input_specs(&pending.inputs)?;
            let req_s1_min = rbf_required_fee(old_fee, old_size, old_size, target_fee_rate, min_relay)
                .unwrap_or_else(|_| old_fee.saturating_add(additional_fee_grains));
            let eff_add = req_s1_min
                .saturating_sub(old_fee)
                .max(additional_fee_grains);
            match build_and_sign_rbf_bump(
                &old_tx,
                input_specs,
                chg_hash,
                chg_pk,
                &chg_sk,
                eff_add,
                dust,
            ) {
                Ok((bump, new_fee)) => {
                    let new_size = bump.tx.to_bytes().len();
                    let min_req = rbf_required_fee(old_fee, old_size, new_size, target_fee_rate, min_relay)
                        .unwrap_or(u64::MAX);
                    if new_fee >= min_req {
                        let new_change = bump
                            .tx
                            .outputs
                            .iter()
                            .find(|o| {
                                o.addr_version == ADDR_VERSION_SQISIGN_L1 && o.addr_hash == chg_hash
                            })
                            .map(|o| o.amount)
                            .unwrap_or(0);
                        let sent_amount: u64 = bump
                            .tx
                            .outputs
                            .iter()
                            .filter(|o| {
                                !(o.addr_version == ADDR_VERSION_SQISIGN_L1 && o.addr_hash == chg_hash)
                            })
                            .map(|o| o.amount)
                            .sum();
                        Some((
                            bump,
                            new_fee,
                            sent_amount,
                            new_change,
                            pending.inputs.clone(),
                            if new_change > 0 { Some(change_idx) } else { None },
                            if new_change > 0 {
                                pending.change_addr_hash_hex.clone()
                            } else {
                                None
                            },
                            None::<u32>,
                        ))
                    } else {
                        None
                    }
                }
                Err(_) => None,
            }
        } else {
            None
        };

        let (
            bump,
            new_fee,
            sent_amount,
            new_change,
            combined_inputs,
            new_change_hd_idx,
            new_change_hash_hex,
            prev_change_index_rollback,
        ) = if let Some(s1) = strategy1_result {
            s1
        } else {
            // Strategy 2 (Pure FSS-RBF Top-Up): keep ALL original outputs verbatim, attach
            // ZERO shrink proofs, and add extra mature unfrozen confirmed UTXO(s)!
            let old_op_keys: BTreeSet<String> = pending
                .inputs
                .iter()
                .map(|u| outpoint_key(&u.outpoint))
                .collect();
            let old_out_sum: u64 = old_tx
                .outputs
                .iter()
                .try_fold(0u64, |acc, o| acc.checked_add(o.amount))
                .ok_or_else(|| ScrupleError::InvalidArgument("old tx output sum overflow".into()))?;
            let old_in_sum: u64 = pending
                .inputs
                .iter()
                .try_fold(0u64, |acc, u| acc.checked_add(u.amount_grains))
                .ok_or_else(|| ScrupleError::InvalidArgument("old tx input sum overflow".into()))?;
            let allow_new_change = old_tx.outputs.len() < MAX_STANDARD_TX_OUTPUTS;

            let mut extra_candidates: Vec<SpendableUtxo> = self
                .state
                .utxos
                .iter()
                .filter(|u| {
                    let k = outpoint_key(&u.outpoint);
                    u.mature
                        && !u.spent_in_mempool
                        && u.addr_version == ADDR_VERSION_SQISIGN_L1
                        && !old_op_keys.contains(&k)
                        && !self.state.frozen_outpoints.contains(&k)
                })
                .cloned()
                .collect();
            extra_candidates.sort_by(|a, b| {
                if allow_new_change {
                    b.amount_grains
                        .cmp(&a.amount_grains)
                        .then_with(|| a.outpoint.cmp(&b.outpoint))
                } else {
                    a.amount_grains
                        .cmp(&b.amount_grains)
                        .then_with(|| a.outpoint.cmp(&b.outpoint))
                }
            });

            let mut combined = pending.inputs.clone();
            let mut combined_in = old_in_sum;
            let orig_out_amounts: Vec<u64> = old_tx.outputs.iter().map(|o| o.amount).collect();
            let prev_chg_idx = self.state.next_change_index;
            let mut built = None;

            for extra in extra_candidates {
                if combined.len() >= MAX_TX_IO {
                    break;
                }
                combined_in = combined_in
                    .checked_add(extra.amount_grains)
                    .ok_or_else(|| ScrupleError::InvalidArgument("RBF input overflow".into()))?;
                combined.push(extra);

                // First try adding a fresh change output for the extra UTXO's remainder.
                if allow_new_change {
                    let mut outs_with_chg = orig_out_amounts.clone();
                    let raw_rem = combined_in.saturating_sub(old_out_sum);
                    outs_with_chg.push(raw_rem);
                    let est_b = estimate_single_sig_tx_bytes(&combined, &outs_with_chg);
                    if est_b <= MAX_TX_SIZE {
                        let req_fee = rbf_required_fee(
                            old_fee,
                            old_size,
                            est_b,
                            target_fee_rate,
                            min_relay,
                        )
                        .map_err(ScrupleError::Crypto)?
                        .max(old_fee.saturating_add(additional_fee_grains));
                        if combined_in >= old_out_sum.saturating_add(req_fee) {
                            let chg_amt = combined_in - old_out_sum - req_fee;
                            if chg_amt >= dust {
                                let chg_addr = self.allocate_change_address()?;
                                let chg_hash: Hash32 = hex::decode(&chg_addr.addr_hash_hex)
                                    .map_err(|e| ScrupleError::Crypto(e.to_string()))?
                                    .try_into()
                                    .map_err(|_| ScrupleError::Crypto("invalid change hash".into()))?;
                                let specs = match self.build_input_specs(&combined) {
                                    Ok(s) => s,
                                    Err(e) => {
                                        self.state.next_change_index = prev_chg_idx;
                                        return Err(e);
                                    }
                                };
                                match build_and_sign_rbf_topup_bump(
                                    &old_tx,
                                    specs,
                                    Some(Output {
                                        addr_version: ADDR_VERSION_SQISIGN_L1,
                                        addr_hash: chg_hash,
                                        amount: chg_amt,
                                    }),
                                    old_fee,
                                    min_relay,
                                ) {
                                    Ok((b, f)) => {
                                        built = Some((
                                            b,
                                            f,
                                            old_out_sum,
                                            chg_amt,
                                            combined.clone(),
                                            Some(chg_addr.index),
                                            Some(chg_addr.addr_hash_hex),
                                            Some(prev_chg_idx),
                                        ));
                                        break;
                                    }
                                    Err(_) => {
                                        self.state.next_change_index = prev_chg_idx;
                                    }
                                }
                            }
                        }
                    }
                }

                // Otherwise try keeping exact original outputs (absorbing strictly sub-dust excess).
                let est_no_chg = estimate_single_sig_tx_bytes(&combined, &orig_out_amounts);
                if est_no_chg <= MAX_TX_SIZE {
                    let req_fee = rbf_required_fee(
                        old_fee,
                        old_size,
                        est_no_chg,
                        target_fee_rate,
                        min_relay,
                    )
                    .map_err(ScrupleError::Crypto)?
                    .max(old_fee.saturating_add(additional_fee_grains));
                    if combined_in >= old_out_sum.saturating_add(req_fee) {
                        let absorbed = (combined_in - old_out_sum) - req_fee;
                        if absorbed < dust {
                            let specs = self.build_input_specs(&combined)?;
                            let (b, f) = build_and_sign_rbf_topup_bump(
                                &old_tx,
                                specs,
                                None,
                                old_fee,
                                min_relay,
                            )
                            .map_err(ScrupleError::Crypto)?;
                            built = Some((
                                b,
                                f,
                                old_out_sum,
                                0,
                                combined.clone(),
                                None,
                                None,
                                None,
                            ));
                            break;
                        }
                    }
                }
            }

            built.ok_or_else(|| {
                self.state.next_change_index = prev_chg_idx;
                ScrupleError::InsufficientFunds {
                    available: combined_in.saturating_sub(old_out_sum),
                    required: old_fee.saturating_add(additional_fee_grains),
                }
            })?
        };

        let bump_hex = hex::encode(bump.to_bytes());
        let new_raw_tx_hex = hex::encode(bump.tx.to_bytes());
        let expected_new_txid = hex::encode(bump.tx.txid());

        // Lock any newly added Strategy-2 top-up inputs BEFORE broadcasting.
        let added_keys: BTreeSet<String> = combined_inputs
            .iter()
            .map(|u| outpoint_key(&u.outpoint))
            .collect();
        let prev_spent_flags: Vec<(String, bool)> = self
            .state
            .utxos
            .iter()
            .filter(|u| added_keys.contains(&outpoint_key(&u.outpoint)))
            .map(|u| (outpoint_key(&u.outpoint), u.spent_in_mempool))
            .collect();
        for u in &mut self.state.utxos {
            if added_keys.contains(&outpoint_key(&u.outpoint)) {
                u.spent_in_mempool = true;
            }
        }

        // Write-ahead track the replacement txid before broadcasting the RBF bump.
        let replacement_record = PendingBroadcastTx {
            txid: expected_new_txid.clone(),
            raw_tx_hex: new_raw_tx_hex.clone(),
            inputs: combined_inputs,
            change_hd_index: new_change_hd_idx,
            change_addr_hash_hex: new_change_hash_hex,
            fee_grains: new_fee,
            created_at_secs: self.clock.now_secs(),
            missing_mempool_syncs: 0,
            fast_fluff: pending.fast_fluff,
            recipient_addresses: pending.recipient_addresses.clone(),
            status: PendingTxStatus::Mempool,
        };
        self.state
            .pending_outgoing
            .insert(expected_new_txid.clone(), replacement_record);
        self.save().await?;

        let bump_res = match self.electrum().bump_transaction(&bump_hex).await {
            Ok(b) => b,
            Err(err) => {
                if is_definite_broadcast_rejection(&err) {
                    self.state.pending_outgoing.remove(&expected_new_txid);
                    if let Some(prev_idx) = prev_change_index_rollback {
                        self.state.next_change_index = prev_idx;
                    }
                    let still_locked: BTreeSet<String> = self
                        .state
                        .pending_outgoing
                        .values()
                        .filter(|p| p.status.locks_inputs())
                        .flat_map(|p| p.inputs.iter().map(|i| outpoint_key(&i.outpoint)))
                        .collect();
                    for u in &mut self.state.utxos {
                        let k = outpoint_key(&u.outpoint);
                        if let Some((_, was_spent)) = prev_spent_flags.iter().find(|(pk, _)| pk == &k)
                            && !still_locked.contains(&k)
                        {
                            u.spent_in_mempool = *was_spent;
                        }
                    }
                    let _ = self.save().await;
                    return Err(err);
                }
                return Err(ScrupleError::OutcomeAmbiguous {
                    detail: format!(
                        "FSS-RBF bump broadcast status unknown for replacement tx {expected_new_txid} ({err})"
                    ),
                    recovery_ref: Some(expected_new_txid),
                });
            }
        };

        if bump_res.txid.len() == 64 && !bump_res.txid.eq_ignore_ascii_case(&expected_new_txid) {
            return Err(ScrupleError::InvalidResponse(format!(
                "Electrum bump returned mismatched txid {} (expected canonical {expected_new_txid})",
                bump_res.txid
            )));
        }

        self.state.pending_outgoing.remove(&norm_id);
        for replaced in &bump_res.replaced_txids {
            self.state
                .pending_outgoing
                .remove(&replaced.to_ascii_lowercase());
        }
        self.save().await?;

        Ok(OnChainSendResult {
            txid: expected_new_txid,
            amount_grains: sent_amount,
            fee_grains: new_fee,
            change_grains: new_change,
            raw_tx_hex: new_raw_tx_hex,
        })
    }

    /// Verify on-chain via `scruple-electrum` that `txid` pays at least `min_amount_grains`
    /// to `expected_address`, failing closed on 0-conf whenever `double_spend_detected` is true
    /// and enforcing SPV dual-root Merkle + header integrity verification on confirmed txs.
    ///
    /// Returns `Ok(Some((paid_grains, confirmed)))` when verified, or `Ok(None)` if not found / insufficient.
    pub async fn verify_payment_to_address(
        &self,
        txid: &str,
        expected_address: &str,
        min_amount_grains: u64,
    ) -> ScrupleResult<Option<(u64, bool)>> {
        let Some(detail) = self
            .verify_payment_detailed(txid, expected_address, min_amount_grains, true)
            .await?
        else {
            return Ok(None);
        };
        if detail.double_spend_detected && !detail.confirmed {
            return Err(ScrupleError::InvalidResponse(format!(
                "0-conf double-spend fraud proof detected on transaction {}",
                detail.txid
            )));
        }
        if detail.confirmed && !detail.spv_merkle_verified {
            return Err(ScrupleError::InvalidResponse(format!(
                "Confirmed transaction {} failed SPV Merkle verification",
                detail.txid
            )));
        }
        Ok(Some((detail.paid_grains, detail.confirmed)))
    }

    /// Full L1 payment verification checking verbose `double_spend_detected`, exact raw
    /// transaction deserialization, and optional Scruple dual-root SPV Merkle inclusion proof.
    pub async fn verify_payment_detailed(
        &self,
        txid: &str,
        expected_address: &str,
        min_amount_grains: u64,
        verify_spv_merkle: bool,
    ) -> ScrupleResult<Option<L1PaymentVerification>> {
        self.verify_payment_detailed_strict(
            txid,
            expected_address,
            min_amount_grains,
            verify_spv_merkle,
            None,
            &[],
        )
        .await
    }

    /// Full L1 payment verification with anti-replay (`min_timestamp_secs`, `excluded_txids`),
    /// fail-closed 0-conf DSProof checks, and SPV dual-root Merkle + header-chain verification.
    pub async fn verify_payment_detailed_strict(
        &self,
        txid: &str,
        expected_address: &str,
        min_amount_grains: u64,
        verify_spv_merkle: bool,
        min_timestamp_secs: Option<i64>,
        excluded_txids: &[String],
    ) -> ScrupleResult<Option<L1PaymentVerification>> {
        let (expected_ver, expected_hash) =
            parse_bech32m_for_network(expected_address, self.state.network)?;
        let client = self.electrum();
        let trimmed_txid = txid.trim().to_ascii_lowercase();

        if excluded_txids
            .iter()
            .any(|seen| seen.trim().eq_ignore_ascii_case(&trimmed_txid))
        {
            return Err(ScrupleError::InvalidArgument(format!(
                "transaction {trimmed_txid} is already linked to another order or trade"
            )));
        }

        // Pin server network & genesis_hash before trusting verification data.
        let _ = client.get_chain_info().await?;

        // Fetch verbose tx for confirmation depth & 0-conf double_spend_detected status.
        let verbose_opt = client.get_transaction_verbose(&trimmed_txid).await?;
        let (paid_grains, confirmations, double_spend_detected, block_height, block_hash, tx_ts) =
            if let Some(vtx) = verbose_opt {
                // NEVER trust verbose JSON `outputs` directly: always decode canonical raw tx
                // bytes (`vtx.hex` or `get_raw_transaction`) and verify `tx.txid() == requested_txid`
                // so SPV Merkle proofs cryptographically bind the outputs.
                let raw_hex = match vtx.hex.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(h) => h.to_string(),
                    None => client
                        .get_raw_transaction(&trimmed_txid)
                        .await?
                        .ok_or_else(|| {
                            ScrupleError::InvalidResponse(format!(
                                "Electrum verbose response for {trimmed_txid} omitted raw tx hex and raw fetch returned None"
                            ))
                        })?,
                };
                let raw_bytes = hex::decode(raw_hex.trim())
                    .map_err(|e| ScrupleError::InvalidResponse(format!("invalid tx hex: {e}")))?;
                let tx = Transaction::from_bytes(&raw_bytes).map_err(ScrupleError::InvalidResponse)?;
                let actual_txid = hex::encode(tx.txid());
                if !actual_txid.eq_ignore_ascii_case(&trimmed_txid) {
                    return Err(ScrupleError::InvalidResponse(
                        "fetched raw transaction txid does not match requested txid".into(),
                    ));
                }
                let paid: u64 = tx
                    .outputs
                    .iter()
                    .filter(|o| o.addr_version == expected_ver && o.addr_hash == expected_hash)
                    .map(|o| o.amount)
                    .try_fold(0u64, u64::checked_add)
                    .ok_or_else(|| ScrupleError::InvalidResponse("output amount overflow".into()))?;
                (
                    paid,
                    vtx.confirmations,
                    vtx.double_spend_detected,
                    vtx.block_height,
                    vtx.block_hash,
                    vtx.timestamp,
                )
            } else {
                // Fallback to raw tx lookup if verbose returned None.
                let Some(raw_hex) = client.get_raw_transaction(&trimmed_txid).await? else {
                    return Ok(None);
                };
                let raw_bytes = hex::decode(raw_hex.trim())
                    .map_err(|e| ScrupleError::InvalidResponse(format!("invalid tx hex: {e}")))?;
                let tx = Transaction::from_bytes(&raw_bytes).map_err(ScrupleError::InvalidResponse)?;
                let actual_txid = hex::encode(tx.txid());
                if !actual_txid.eq_ignore_ascii_case(&trimmed_txid) {
                    return Err(ScrupleError::InvalidResponse(
                        "fetched raw transaction txid does not match requested txid".into(),
                    ));
                }
                let paid: u64 = tx
                    .outputs
                    .iter()
                    .filter(|o| o.addr_version == expected_ver && o.addr_hash == expected_hash)
                    .map(|o| o.amount)
                    .try_fold(0u64, u64::checked_add)
                    .ok_or_else(|| ScrupleError::InvalidResponse("output amount overflow".into()))?;
                // Fail CLOSED if 0-conf DSProof lookup fails in raw fallback!
                let dsps = client.get_double_spend_proofs().await?;
                let ds = dsps.iter().any(|d| {
                    d.original_txid.eq_ignore_ascii_case(&actual_txid)
                        || d.conflicting_txid
                            .as_deref()
                            .is_some_and(|c| c.eq_ignore_ascii_case(&actual_txid))
                });
                (paid, 0, ds, None, None, None)
            };

        if let (Some(min_ts), Some(ts)) = (min_timestamp_secs, tx_ts)
            && min_ts > 0
            && ts > 0
            && ts < min_ts.saturating_sub(600)
        {
            return Err(ScrupleError::InvalidArgument(format!(
                "transaction {trimmed_txid} predates order creation timestamp (replay rejected)"
            )));
        }

        if paid_grains < min_amount_grains {
            return Ok(None);
        }
        let confirmed = confirmations > 0;
        if confirmed
            && !verify_spv_merkle
            && let Some(min_ts) = min_timestamp_secs
            && min_ts > 0
            && tx_ts.is_none_or(|ts| ts <= 0)
        {
            return Err(ScrupleError::InvalidResponse(format!(
                "confirmed transaction {trimmed_txid} missing timestamp for replay validation"
            )));
        }
        let mut spv_merkle_verified = false;
        if verify_spv_merkle && confirmed {
            let height = block_height.ok_or_else(|| {
                ScrupleError::InvalidResponse(format!(
                    "confirmed transaction {trimmed_txid} missing block_height for SPV Merkle verification"
                ))
            })?;
            let proof = client.get_transaction_merkle(&trimmed_txid, height).await?;
            let header = client.get_block_header(height).await?;
            header
                .verify_integrity()
                .map_err(|e| ScrupleError::InvalidResponse(format!("SPV header integrity failed: {e}")))?;
            if header.timestamp == 0 {
                return Err(ScrupleError::InvalidResponse(format!(
                    "SPV header at height {height} missing block timestamp"
                )));
            }
            let now_secs = self.clock.now_secs();
            if now_secs > 0 && header.timestamp > now_secs.saturating_add(MAX_FUTURE_BLOCK_TIME) {
                return Err(ScrupleError::InvalidResponse(format!(
                    "SPV header at height {height} has future timestamp {} exceeding local clock {} + {}s",
                    header.timestamp, now_secs, MAX_FUTURE_BLOCK_TIME
                )));
            }
            let hdr_ts = i64::try_from(header.timestamp).map_err(|_| {
                ScrupleError::InvalidResponse(format!(
                    "SPV header at height {height} timestamp overflows i64"
                ))
            })?;
            if let Some(ts) = tx_ts
                && ts > 0
                && ts != hdr_ts
            {
                return Err(ScrupleError::InvalidResponse(format!(
                    "Electrum verbose timestamp ({ts}) disagrees with BLAKE3-verified block header timestamp ({hdr_ts}) for tx {trimmed_txid}"
                )));
            }
            if let Some(min_ts) = min_timestamp_secs
                && min_ts > 0
                && hdr_ts < min_ts.saturating_sub(600)
            {
                return Err(ScrupleError::InvalidArgument(format!(
                    "transaction {trimmed_txid} confirmed in block at {hdr_ts} predates order creation timestamp {min_ts} (replay rejected)"
                )));
            }
            if let Some(ref expected_bh) = block_hash
                && !expected_bh.trim().is_empty()
                && !header.hash.eq_ignore_ascii_case(expected_bh.trim())
            {
                return Err(ScrupleError::InvalidResponse(format!(
                    "SPV header hash mismatch for tx {trimmed_txid} at height {height}"
                )));
            }
            if height > 0 {
                let parent = client.get_block_header(height - 1).await?;
                parent.verify_integrity().map_err(|e| {
                    ScrupleError::InvalidResponse(format!("SPV parent header integrity failed: {e}"))
                })?;
                if !header.prev_hash.eq_ignore_ascii_case(parent.hash.trim()) {
                    return Err(ScrupleError::InvalidResponse(format!(
                        "SPV header chain linkage broken between heights {} and {height}",
                        height - 1
                    )));
                }
            }
            if !verify_tx_merkle_inclusion(&trimmed_txid, &proof, &header.merkle_root) {
                return Err(ScrupleError::InvalidResponse(format!(
                    "SPV dual-root Merkle inclusion proof failed for tx {trimmed_txid} at height {height}"
                )));
            }
            spv_merkle_verified = true;
        }

        Ok(Some(L1PaymentVerification {
            txid: trimmed_txid,
            paid_grains,
            confirmations,
            confirmed,
            double_spend_detected,
            block_height,
            spv_merkle_verified,
        }))
    }

    // -----------------------------------------------------------------------
    // Native `xsl2:` M-of-N Multisig Vaults & Offline PartialTx Workflow (P2-4)
    // -----------------------------------------------------------------------

    /// Derive this wallet's 83-byte SQIsign cosigner public key (`scruple-ms-hd-v1`)
    /// at `(account, 0)` for sharing with multisig cosigners (zero secrets exposed).
    pub fn my_multisig_pubkey_hex(&self, account: u32) -> String {
        hex::encode(derive_multisig_pubkey(&self.master_seed, account, 0))
    }

    /// Derive this wallet's SQIsign cosigner `(pubkey, Zeroizing<sk>)` at `(account, index)`.
    pub fn my_multisig_keypair(
        &self,
        account: u32,
        index: u32,
    ) -> ([u8; PK_LEN], Zeroizing<Vec<u8>>) {
        derive_multisig_keypair(&self.master_seed, account, index)
    }

    /// Derive `count` consecutive multisig HD public keys (`0..count`) for `account`.
    pub fn derive_my_multisig_pubkey_pool(
        &self,
        account: u32,
        count: u32,
    ) -> ScrupleResult<Vec<[u8; PK_LEN]>> {
        if count == 0 || count > nostrblue_protocol::scruple_types::MAX_MULTISIG_POOL_SIZE {
            return Err(ScrupleError::InvalidArgument(format!(
                "multisig pool_size {count} out of range 1..={}",
                nostrblue_protocol::scruple_types::MAX_MULTISIG_POOL_SIZE
            )));
        }
        let mut out = Vec::with_capacity(count as usize);
        for idx in 0..count {
            out.push(derive_multisig_pubkey(&self.master_seed, account, idx));
        }
        Ok(out)
    }

    /// Look up a saved local multisig vault by its hex `vault_id`.
    pub fn get_multisig_vault(&self, vault_id: &str) -> Option<&MultisigVault> {
        let norm = vault_id.trim().to_ascii_lowercase();
        self.state
            .multisig_vaults
            .iter()
            .find(|v| v.id.eq_ignore_ascii_case(&norm))
    }

    /// Insert or update a validated `MultisigVault` in encrypted L1 state and persist.
    pub async fn upsert_multisig_vault(
        &mut self,
        vault: MultisigVault,
    ) -> ScrupleResult<MultisigVault> {
        vault.validate()?;
        if let Some(existing) = self
            .state
            .multisig_vaults
            .iter_mut()
            .find(|v| v.id == vault.id)
        {
            *existing = vault.clone();
        } else {
            self.state.multisig_vaults.push(vault.clone());
        }
        self.save().await?;
        Ok(vault)
    }

    /// Return UI summaries for all saved multisig vaults (zero secrets).
    pub fn multisig_vault_summaries(&self) -> Vec<MultisigVaultSummary> {
        let pk0_acc0 = derive_multisig_pubkey(&self.master_seed, 0, 0);
        self.state
            .multisig_vaults
            .iter()
            .filter_map(|v| {
                let bech32m_address = v
                    .address_bech32m_at(self.state.network, v.current_receive_index())
                    .ok()?;
                let security_code = v.security_code(self.state.network).ok()?;
                let my_pk0 = if v.account == 0 {
                    pk0_acc0
                } else {
                    derive_multisig_pubkey(&self.master_seed, v.account, 0)
                };
                let is_local_cosigner = v
                    .cosigners
                    .iter()
                    .any(|c| c.pubkey_bytes().ok() == Some(my_pk0));
                let (balance_grains, utxo_count) = self
                    .state
                    .multisig_vault_balances
                    .get(&v.id)
                    .copied()
                    .unwrap_or((0, 0));
                Some(MultisigVaultSummary {
                    id: v.id.clone(),
                    name: v.name.clone(),
                    threshold: v.threshold,
                    total_cosigners: v.cosigners.len(),
                    pool_size: v.pool_size(),
                    account: v.account,
                    bech32m_address,
                    security_code,
                    is_local_cosigner,
                    balance_grains,
                    utxo_count,
                    cosigner_labels: v.cosigners.iter().map(|c| c.label.clone()).collect(),
                })
            })
            .collect()
    }

    /// Return all trusted address hashes owned across all saved local multisig vaults.
    pub fn trusted_multisig_addr_hashes(&self) -> BTreeSet<Hash32> {
        let mut set = BTreeSet::new();
        for v in &self.state.multisig_vaults {
            if let Ok(hashes) = v.all_addr_hashes() {
                set.extend(hashes);
            }
        }
        set
    }

    /// Import and validate a zero-secret `.scruple-vault.json` backup into encrypted state.
    pub async fn import_multisig_vault_backup(&mut self, json: &str) -> ScrupleResult<MultisigVault> {
        let cfg = VaultBackupConfig::from_json(json)?;
        let vault = cfg.into_validated_vault(self.state.network)?;
        if let Some(existing) = self
            .state
            .multisig_vaults
            .iter_mut()
            .find(|v| v.id == vault.id)
        {
            *existing = vault.clone();
        } else {
            self.state.multisig_vaults.push(vault.clone());
        }
        self.save().await?;
        Ok(vault)
    }

    /// Export a self-verifying zero-secret `.scruple-vault.json` backup for `vault_id`.
    pub fn export_multisig_vault_backup(&self, vault_id: &str) -> ScrupleResult<String> {
        let norm = vault_id.trim().to_ascii_lowercase();
        let vault = self
            .state
            .multisig_vaults
            .iter()
            .find(|v| v.id.eq_ignore_ascii_case(&norm))
            .ok_or_else(|| ScrupleError::InvalidArgument(format!("multisig vault {norm} not found")))?;
        VaultBackupConfig::from_vault(self.state.network, vault)?.to_json_pretty()
    }

    /// Remove a saved multisig vault from local state (watch-only metadata only; never burns funds).
    pub async fn remove_multisig_vault(&mut self, vault_id: &str) -> ScrupleResult<bool> {
        let norm = vault_id.trim().to_ascii_lowercase();
        let before = self.state.multisig_vaults.len();
        self.state
            .multisig_vaults
            .retain(|v| !v.id.eq_ignore_ascii_case(&norm));
        self.state.multisig_vault_balances.remove(&norm);
        let removed = self.state.multisig_vaults.len() < before;
        if removed {
            self.save().await?;
        }
        Ok(removed)
    }

    /// Sync watch-only balance & UTXOs for `vault_id` via `scruple-electrum`, performing
    /// BIP-44 gap discovery across rotating vault pools and advancing `vault.next_receive_index`
    /// and `vault.next_change_index` past the highest used receive/change indices observed in
    /// transaction history or the live UTXO set.
    pub async fn sync_multisig_vault(
        &mut self,
        vault_id: &str,
    ) -> ScrupleResult<(u64, Vec<SpendableUtxo>)> {
        let norm = vault_id.trim().to_ascii_lowercase();
        let vault = self
            .state
            .multisig_vaults
            .iter()
            .find(|v| v.id.eq_ignore_ascii_case(&norm))
            .cloned()
            .ok_or_else(|| ScrupleError::InvalidArgument(format!("multisig vault {norm} not found")))?;
        let client = self.electrum();
        let pool_size = vault.pool_size();
        let mut used_indices: BTreeSet<u32> = BTreeSet::new();
        let mut utxos: Vec<SpendableUtxo> = Vec::new();

        if !vault.is_rotating() {
            let descs = vault.all_descriptors_up_to(1)?;
            let addrs: Vec<(String, u32)> = descs
                .iter()
                .map(|(idx, h, _)| (hex::encode(h), *idx))
                .collect();
            utxos = client.get_utxos(&addrs).await?;
        } else {
            let gap_span = HD_GAP_LIMIT.saturating_mul(2);
            let mut scanned_up_to: u32 = 0;
            let mut target_cap: u32 = vault
                .next_receive_index
                .max(vault.next_change_index)
                .saturating_add(gap_span)
                .min(pool_size)
                .max(1);

            while scanned_up_to < target_cap {
                let slice_descs = vault.descriptors_in_range(scanned_up_to, target_cap)?;
                let slice_addrs: Vec<(String, u32)> = slice_descs
                    .iter()
                    .map(|(idx, h, _)| (hex::encode(h), *idx))
                    .collect();
                let slice_hashes: Vec<String> =
                    slice_addrs.iter().map(|(h, _)| h.clone()).collect();

                let seen_set: BTreeSet<String> = client
                    .get_seen_addresses(&slice_hashes)
                    .await?
                    .into_iter()
                    .map(|h| h.to_ascii_lowercase())
                    .collect();
                for (hash, idx) in &slice_addrs {
                    if seen_set.contains(hash) {
                        used_indices.insert(*idx);
                    }
                }

                let slice_utxos = client.get_utxos(&slice_addrs).await?;
                for u in &slice_utxos {
                    used_indices.insert(u.hd_index);
                }
                utxos.extend(slice_utxos);

                scanned_up_to = target_cap;

                let expanded_cap = match used_indices.iter().copied().max() {
                    Some(highest) => highest
                        .saturating_add(gap_span)
                        .saturating_add(1)
                        .min(pool_size),
                    None => scanned_up_to,
                };
                if expanded_cap <= scanned_up_to {
                    break;
                }
                target_cap = expanded_cap;
            }
        }

        let balance: u64 = utxos
            .iter()
            .filter(|u| !u.spent_in_mempool)
            .fold(0u64, |acc, u| acc.saturating_add(u.amount_grains));
        if let Some(stored) = self
            .state
            .multisig_vaults
            .iter_mut()
            .find(|v| v.id.eq_ignore_ascii_case(&norm))
        {
            stored.advance_indices_past_used(&used_indices);
        }
        self.state
            .multisig_vault_balances
            .insert(vault.id.clone(), (balance, utxos.len()));
        self.save().await?;
        Ok((balance, utxos))
    }

    /// Propose a canonical unsigned `PartialTx` JSON spending from `vault_id` to `to_address`.
    /// For rotating vaults, monotonically advances `vault.next_change_index` whenever a change
    /// output is generated (rolling back on persistence failure) so consecutive proposals never
    /// reuse the same change address.
    pub async fn propose_multisig_partial_tx(
        &mut self,
        vault_id: &str,
        to_address: &str,
        amount_grains: u64,
        fee_rate_override: Option<u64>,
    ) -> ScrupleResult<(String, PartialTxInspection)> {
        let (recipient_version, recipient_hash) =
            parse_bech32m_for_network(to_address.trim(), self.state.network).map_err(|e| {
                ScrupleError::InvalidArgument(format!("invalid Bech32m Scruple address: {e}"))
            })?;
        let norm = vault_id.trim().to_ascii_lowercase();
        let (_, utxos) = self.sync_multisig_vault(&norm).await?;
        let vault = self
            .state
            .multisig_vaults
            .iter()
            .find(|v| v.id.eq_ignore_ascii_case(&norm))
            .cloned()
            .ok_or_else(|| ScrupleError::InvalidArgument(format!("multisig vault {norm} not found")))?;
        let max_utxo_idx = utxos.iter().map(|u| u.hd_index).max().unwrap_or(0);
        let scan_cap = vault
            .next_receive_index
            .max(vault.next_change_index)
            .max(max_utxo_idx)
            .saturating_add(HD_GAP_LIMIT.saturating_mul(2))
            .min(vault.pool_size())
            .max(1);
        let mut descs_by_hash: BTreeMap<Hash32, MultisigDescriptor> = BTreeMap::new();
        for (_, h, d) in vault.all_descriptors_up_to(scan_cap)? {
            descs_by_hash.insert(h, d);
        }
        let change_idx = vault.current_change_index();
        let change_hash = vault.addr_hash_at(change_idx)?;
        let mut spendable = Vec::new();
        for u in utxos {
            if !u.mature || u.spent_in_mempool {
                continue;
            }
            let Ok(txid_raw) = hex::decode(&u.txid) else {
                continue;
            };
            let Ok(txid) = <[u8; 32]>::try_from(txid_raw.as_slice()) else {
                continue;
            };
            let Ok(ah_raw) = hex::decode(&u.addr_hash_hex) else {
                continue;
            };
            let Ok(ah) = <[u8; 32]>::try_from(ah_raw.as_slice()) else {
                continue;
            };
            spendable.push((
                u.outpoint,
                Utxo {
                    txid,
                    output: Output {
                        addr_version: u.addr_version,
                        addr_hash: ah,
                        amount: u.amount_grains,
                    },
                    is_coinbase: u.is_coinbase,
                },
            ));
        }
        let fee_rate = fee_rate_override
            .unwrap_or(self.state.fee_presets.normal)
            .max(self.min_fee_rate());
        let partial = PartialTx::propose_for_vault(
            &descs_by_hash,
            change_hash,
            &spendable,
            recipient_version,
            recipient_hash,
            amount_grains,
            fee_rate,
        )?;
        let trusted = self.trusted_multisig_addr_hashes();
        let inspection = partial.inspect(self.state.network, &trusted)?;
        let json = partial.to_json_pretty()?;

        let used_change_output = vault.is_rotating()
            && partial.outputs.iter().any(|o| {
                o.addr_version == ADDR_VERSION_MULTISIG_SQISIGN_L1 && o.addr_hash == change_hash
            });
        if used_change_output {
            let mut prev_change_index = None;
            if let Some(stored) = self
                .state
                .multisig_vaults
                .iter_mut()
                .find(|v| v.id.eq_ignore_ascii_case(&norm))
            {
                let prev = stored.next_change_index;
                if stored.advance_change_index_after_use(change_idx) {
                    prev_change_index = Some(prev);
                }
            }
            if let Some(prev) = prev_change_index
                && let Err(e) = self.save().await
            {
                if let Some(stored) = self
                    .state
                    .multisig_vaults
                    .iter_mut()
                    .find(|v| v.id.eq_ignore_ascii_case(&norm))
                {
                    stored.next_change_index = prev;
                }
                return Err(e);
            }
        }
        Ok((json, inspection))
    }

    /// Inspect an offline `PartialTx` JSON using ONLY trusted local saved vaults for change tagging.
    pub fn inspect_partial_tx(&self, json: &str) -> ScrupleResult<PartialTxInspection> {
        let partial = PartialTx::from_json(json)?;
        let trusted = self.trusted_multisig_addr_hashes();
        partial.inspect(self.state.network, &trusted)
    }

    /// Offline-sign a `PartialTx` JSON with this wallet's matching SQIsign key(s).
    pub fn sign_partial_tx(
        &self,
        json: &str,
    ) -> ScrupleResult<(String, usize, PartialTxInspection)> {
        let mut partial = PartialTx::from_json(json)?;
        let single_indices: Vec<u32> = self.state.derived_addresses.keys().copied().collect();
        let added = partial.sign_with_seed(
            &self.master_seed,
            self.state.network,
            &self.state.multisig_vaults,
            &single_indices,
        )?;
        let trusted = self.trusted_multisig_addr_hashes();
        let inspection = partial.inspect(self.state.network, &trusted)?;
        let out_json = partial.to_json_pretty()?;
        Ok((out_json, added, inspection))
    }

    /// Merge cosigner signatures from `other_json` into `base_json`.
    pub fn merge_partial_txs(
        &self,
        base_json: &str,
        other_json: &str,
    ) -> ScrupleResult<(String, usize, PartialTxInspection)> {
        let mut base = PartialTx::from_json(base_json)?;
        let other = PartialTx::from_json(other_json)?;
        let added = base.merge_signatures(&other)?;
        let trusted = self.trusted_multisig_addr_hashes();
        let inspection = base.inspect(self.state.network, &trusted)?;
        let out_json = base.to_json_pretty()?;
        Ok((out_json, added, inspection))
    }

    /// Finalize a fully-signed `PartialTx` JSON into a canonical `Transaction` and broadcast it.
    pub async fn finalize_and_broadcast_partial_tx(
        &self,
        json: &str,
        fast_fluff: bool,
    ) -> ScrupleResult<OnChainSendResult> {
        let partial = PartialTx::from_json(json)?;
        let tx = partial.finalize()?;
        let expected_txid = hex::encode(tx.txid());
        let raw_tx_hex = hex::encode(tx.to_bytes());
        let total_in: u64 = partial
            .spent_inputs
            .iter()
            .fold(0u64, |acc, i| acc.saturating_add(i.utxo.output.amount));
        let total_out: u64 = partial
            .outputs
            .iter()
            .fold(0u64, |acc, o| acc.saturating_add(o.amount));
        let fee_grains = total_in.saturating_sub(total_out);

        let broadcast = self
            .electrum()
            .broadcast_transaction(&raw_tx_hex, fast_fluff)
            .await?;
        if broadcast.txid.len() == 64 && !broadcast.txid.eq_ignore_ascii_case(&expected_txid) {
            return Err(ScrupleError::InvalidResponse(format!(
                "Electrum broadcast returned mismatched txid {} (expected canonical {expected_txid})",
                broadcast.txid
            )));
        }
        Ok(OnChainSendResult {
            txid: expected_txid,
            amount_grains: total_out,
            fee_grains,
            change_grains: 0,
            raw_tx_hex,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onchain::tx::{expected_genesis_hash, OutPoint, Output, SingleSigInputSpec};
    use crate::traits::{HttpResponse, ScrupleClock, ScrupleStorage, ScrupleTransport, TransportError};
    use async_trait::async_trait;
    use scruple_cash_core::{
        address_hash_from_pubkey, derive_child_seed, generate_keypair_from_seed,
        mnemonic_to_master_seed, parse_mnemonic_24,
    };
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    const GOLDEN_24W: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";

    #[derive(Default)]
    struct MemStorage(Mutex<BTreeMap<String, Vec<u8>>>);

    #[async_trait(?Send)]
    impl ScrupleStorage for MemStorage {
        async fn load_blob(&self, key: &str) -> ScrupleResult<Option<Vec<u8>>> {
            Ok(self.0.lock().unwrap().get(key).cloned())
        }
        async fn save_blob(&self, key: &str, data: &[u8]) -> ScrupleResult<()> {
            self.0.lock().unwrap().insert(key.to_string(), data.to_vec());
            Ok(())
        }
        async fn delete_blob(&self, key: &str) -> ScrupleResult<()> {
            self.0.lock().unwrap().remove(key);
            Ok(())
        }
    }

    struct FixedClock(u64);
    impl ScrupleClock for FixedClock {
        fn now_secs(&self) -> u64 {
            self.0
        }
    }

    #[tokio::test]
    async fn fails_closed_on_0conf_dsproof_lookup_error() {
        let m = parse_mnemonic_24(GOLDEN_24W).unwrap();
        let seed = mnemonic_to_master_seed(&m, "");
        let (in_pk, in_sk) = generate_keypair_from_seed(derive_child_seed(&seed, 0));
        let in_hash = address_hash_from_pubkey(&in_pk);
        let (dst_addr, _, _, dst_hash) = derive_l1_keypair(&seed, Network::Mainnet, 1);

        let utxo = Utxo {
            txid: [0x11u8; 32],
            output: Output {
                addr_version: ADDR_VERSION_SQISIGN_L1,
                addr_hash: in_hash,
                amount: 100_000,
            },
            is_coinbase: false,
        };
        let (tx, _fee) = build_and_sign_single_sig_tx(
            vec![SingleSigInputSpec {
                outpoint: OutPoint {
                    height: 10,
                    tx_index: 1,
                    out_index: 0,
                },
                utxo,
                pubkey: in_pk,
                secret_key: zeroize::Zeroizing::new(in_sk.to_vec()),
            }],
            vec![Output {
                addr_version: ADDR_VERSION_SQISIGN_L1,
                addr_hash: dst_hash,
                amount: 95_000,
            }],
        )
        .unwrap();
        let txid_hex = hex::encode(tx.txid());
        let raw_hex = hex::encode(tx.to_bytes());

        struct DsProofErrorTransport {
            raw_hex: String,
        }

        #[async_trait(?Send)]
        impl ScrupleTransport for DsProofErrorTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/health") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: br#"{"height":100,"tip_hash":"abcd","mempool_txs":1}"#.to_vec(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    body: Vec::new(),
                })
            }

            async fn post_json(&self, _url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
                let v: serde_json::Value = serde_json::from_str(body_json).unwrap();
                let id = v["id"].as_u64().unwrap();
                let method = v["method"].as_str().unwrap();
                match method {
                    "server.features" => Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "network": "mainnet",
                                "genesis_hash": hex::encode(expected_genesis_hash(Network::Mainnet)),
                                "coinbase_maturity": 24,
                                "dust_floor": 5000,
                                "min_relay_fee_per_byte": 1
                            }
                        }))
                        .unwrap(),
                    }),
                    "blockchain.transaction.get" => {
                        let verbose = v["params"][1].as_bool().unwrap_or(false);
                        if verbose {
                            // Force raw-tx fallback path.
                            Ok(HttpResponse {
                                status: 200,
                                body: serde_json::to_vec(&json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": serde_json::Value::Null
                                }))
                                .unwrap(),
                            })
                        } else {
                            Ok(HttpResponse {
                                status: 200,
                                body: serde_json::to_vec(&json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": self.raw_hex
                                }))
                                .unwrap(),
                            })
                        }
                    }
                    "blockchain.dsproof.list" => {
                        Err(TransportError::Timeout("dsproof endpoint timed out".into()))
                    }
                    _ => Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&json!({"jsonrpc":"2.0","id":id,"result":null})).unwrap(),
                    }),
                }
            }
        }

        let engine = ScrupleOnChainEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_dsproof_fail_closed",
            Some("https://electrum.scruple.money"),
            Arc::new(DsProofErrorTransport { raw_hex }),
            Arc::new(MemStorage::default()),
            Arc::new(FixedClock(1_796_500_000)),
        )
        .await
        .unwrap();

        let err = engine
            .verify_payment_detailed(&txid_hex, &dst_addr.address, 95_000, true)
            .await
            .unwrap_err();
        assert!(
            matches!(err, ScrupleError::Transport(_)),
            "0-conf DSProof lookup error MUST fail closed, got: {err:?}"
        );
    }

    #[tokio::test]
    async fn fss_rbf_strategy2_tops_up_send_max_tx_with_zero_shrink_proofs() {
        let seen_bump_hex: Arc<std::sync::Mutex<Option<String>>> =
            Arc::new(std::sync::Mutex::new(None));
        struct BumpCaptureTransport {
            seen_bump_hex: Arc<std::sync::Mutex<Option<String>>>,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for BumpCaptureTransport {
            async fn get(&self, _url: &str) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse { status: 404, body: vec![] })
            }
            async fn post_json(&self, _url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
                let v: serde_json::Value = serde_json::from_str(body_json).unwrap();
                let id = v["id"].as_u64().unwrap();
                let method = v["method"].as_str().unwrap();
                if method == "blockchain.transaction.bump" {
                    let bump_hex = v["params"][0].as_str().unwrap().to_string();
                    let bump_bytes = hex::decode(&bump_hex).unwrap();
                    let bump = crate::onchain::tx::TxBump::from_bytes(&bump_bytes).unwrap();
                    let txid = hex::encode(bump.tx.txid());
                    *self.seen_bump_hex.lock().unwrap() = Some(bump_hex);
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "txid": txid,
                                "fee": 5_000,
                                "bytes": bump.tx.to_bytes().len(),
                                "replaced_txids": []
                            }
                        }))
                        .unwrap(),
                    });
                }
                Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&json!({"jsonrpc":"2.0","id":id,"result":null})).unwrap(),
                })
            }
        }

        let mut engine = ScrupleOnChainEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_rbf_s2",
            Some("https://electrum.scruple.money"),
            Arc::new(BumpCaptureTransport {
                seen_bump_hex: Arc::clone(&seen_bump_hex),
            }),
            Arc::new(MemStorage::default()),
            Arc::new(FixedClock(1_796_500_000)),
        )
        .await
        .unwrap();

        let (rx0, in_pk, in_sk, in_hash) = derive_l1_keypair(&engine.master_seed, Network::Mainnet, 0);
        let (rx2, _, _, _) = derive_l1_keypair(&engine.master_seed, Network::Mainnet, 2);
        let (_, _, _, dst_hash) = derive_l1_keypair(&engine.master_seed, Network::Mainnet, 4);

        let orig_utxo = SpendableUtxo {
            outpoint: crate::onchain::tx::OutPoint { height: 50, tx_index: 0, out_index: 0 },
            txid: "11".repeat(32),
            addr_version: ADDR_VERSION_SQISIGN_L1,
            addr_hash_hex: rx0.addr_hash_hex.clone(),
            hd_index: 0,
            amount_grains: 100_000,
            is_coinbase: false,
            mature: true,
            spent_in_mempool: true,
        };
        let extra_utxo = SpendableUtxo {
            outpoint: crate::onchain::tx::OutPoint { height: 55, tx_index: 1, out_index: 0 },
            txid: "22".repeat(32),
            addr_version: ADDR_VERSION_SQISIGN_L1,
            addr_hash_hex: rx2.addr_hash_hex.clone(),
            hd_index: 2,
            amount_grains: 50_000,
            is_coinbase: false,
            mature: true,
            spent_in_mempool: false,
        };
        // 1-output Send Max tx (no change output at all!).
        let (old_tx, old_fee) = build_and_sign_single_sig_tx(
            vec![SingleSigInputSpec {
                outpoint: orig_utxo.outpoint,
                utxo: Utxo {
                    txid: [0x11u8; 32],
                    output: Output {
                        addr_version: ADDR_VERSION_SQISIGN_L1,
                        addr_hash: in_hash,
                        amount: 100_000,
                    },
                    is_coinbase: false,
                },
                pubkey: in_pk,
                secret_key: in_sk,
            }],
            vec![Output {
                addr_version: ADDR_VERSION_SQISIGN_L1,
                addr_hash: dst_hash,
                amount: 99_000,
            }],
        )
        .unwrap();
        let old_txid = hex::encode(old_tx.txid());
        engine.state.utxos = vec![orig_utxo.clone(), extra_utxo];
        engine.state.pending_outgoing.insert(
            old_txid.clone(),
            PendingBroadcastTx {
                txid: old_txid.clone(),
                raw_tx_hex: hex::encode(old_tx.to_bytes()),
                inputs: vec![orig_utxo],
                change_hd_index: None,
                change_addr_hash_hex: None,
                fee_grains: old_fee,
                created_at_secs: 1_796_500_000,
                missing_mempool_syncs: 0,
                fast_fluff: false,
                recipient_addresses: vec![],
                status: PendingTxStatus::Mempool,
            },
        );

        let res = engine.bump_tx_fee(&old_txid, 4_000).await.unwrap();
        assert!(res.fee_grains >= old_fee + 4_000);
        assert!(res.change_grains >= L1_DUST_FLOOR_GRAINS);

        let bump_hex = seen_bump_hex.lock().unwrap().clone().unwrap();
        let bump = crate::onchain::tx::TxBump::from_bytes(&hex::decode(&bump_hex).unwrap()).unwrap();
        assert!(
            bump.shrink_proofs.is_empty(),
            "Strategy 2 pure FSS-RBF top-up must attach 0 shrink proofs"
        );
        assert_eq!(bump.tx.inputs.len(), 2);
        assert!(
            bump.tx
                .outputs
                .iter()
                .any(|o| o.addr_hash == dst_hash && o.amount == 99_000),
            "original recipient output must be preserved verbatim"
        );
    }

    #[tokio::test]
    async fn reconcile_preserves_pending_lock_when_tip_behind_input_height() {
        struct BehindIndexerTransport;
        #[async_trait(?Send)]
        impl ScrupleTransport for BehindIndexerTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/health") {
                    // Indexer lagged at height 100 while pending tx spends a height-120 UTXO!
                    return Ok(HttpResponse {
                        status: 503,
                        body: br#"{"height":100,"node_height":125,"synced":false,"tip_hash":"1111","mempool_txs":0}"#.to_vec(),
                    });
                }
                Ok(HttpResponse { status: 404, body: vec![] })
            }
            async fn post_json(&self, _url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
                let v: serde_json::Value = serde_json::from_str(body_json).unwrap();
                if let Some(arr) = v.as_array() {
                    let responses: Vec<serde_json::Value> = arr
                        .iter()
                        .map(|req| {
                            let id = req["id"].as_u64().unwrap();
                            let m = req["method"].as_str().unwrap();
                            let res = if m == "blockchain.address.get_history" {
                                json!({"total": 0, "items": []})
                            } else {
                                json!([])
                            };
                            json!({"jsonrpc":"2.0","id":id,"result":res})
                        })
                        .collect();
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&responses).unwrap(),
                    });
                }
                let id = v["id"].as_u64().unwrap();
                let method = v["method"].as_str().unwrap();
                let result = match method {
                    "server.features" => json!({
                        "network": "mainnet",
                        "genesis_hash": hex::encode(expected_genesis_hash(Network::Mainnet)),
                        "coinbase_maturity": 24,
                        "dust_floor": 5000,
                        "min_relay_fee_per_byte": 1
                    }),
                    "blockchain.dsproof.list" => json!([]),
                    "mempool.get_fee_histogram" => json!([]),
                    _ => serde_json::Value::Null,
                };
                Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&json!({"jsonrpc":"2.0","id":id,"result":result})).unwrap(),
                })
            }
        }

        let mut engine = ScrupleOnChainEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_reconcile_behind",
            Some("https://electrum.scruple.money"),
            Arc::new(BehindIndexerTransport),
            Arc::new(MemStorage::default()),
            Arc::new(FixedClock(1_796_500_000)),
        )
        .await
        .unwrap();
        let txid = "aa".repeat(32);
        engine.state.pending_outgoing.insert(
            txid.clone(),
            PendingBroadcastTx {
                txid: txid.clone(),
                raw_tx_hex: "00".into(),
                inputs: vec![SpendableUtxo {
                    outpoint: crate::onchain::tx::OutPoint {
                        height: 120,
                        tx_index: 0,
                        out_index: 0,
                    },
                    txid: "bb".repeat(32),
                    addr_version: 1,
                    addr_hash_hex: "cc".repeat(32),
                    hd_index: 0,
                    amount_grains: 50_000,
                    is_coinbase: false,
                    mature: true,
                    spent_in_mempool: true,
                }],
                change_hd_index: None,
                change_addr_hash_hex: None,
                fee_grains: 500,
                created_at_secs: 1_796_499_000,
                missing_mempool_syncs: 5,
                fast_fluff: false,
                recipient_addresses: vec![],
                status: PendingTxStatus::Mempool,
            },
        );

        let _ = engine.sync().await.unwrap();
        assert!(
            engine.state.pending_outgoing.contains_key(&txid),
            "pending lock MUST be preserved while indexer tip (100) < input height (120)"
        );
    }

    #[tokio::test]
    async fn rolls_back_next_change_index_on_signing_error() {
        struct NeverCalledTransport;
        #[async_trait(?Send)]
        impl ScrupleTransport for NeverCalledTransport {
            async fn get(&self, _url: &str) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse { status: 500, body: vec![] })
            }
            async fn post_json(&self, _url: &str, _b: &str) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse { status: 500, body: vec![] })
            }
        }
        let mut engine = ScrupleOnChainEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_chg_rollback",
            Some("https://electrum.scruple.money"),
            Arc::new(NeverCalledTransport),
            Arc::new(MemStorage::default()),
            Arc::new(FixedClock(1_796_500_000)),
        )
        .await
        .unwrap();

        let (rx0, _, _, _) = derive_l1_keypair(&engine.master_seed, Network::Mainnet, 0);
        let (dst, _, _, _) = derive_l1_keypair(&engine.master_seed, Network::Mainnet, 2);
        // Corrupt UTXO txid hex so `build_input_specs` fails AFTER `allocate_change_address()`!
        engine.state.utxos = vec![SpendableUtxo {
            outpoint: crate::onchain::tx::OutPoint { height: 10, tx_index: 0, out_index: 0 },
            txid: "not-valid-hex".into(),
            addr_version: 1,
            addr_hash_hex: rx0.addr_hash_hex,
            hd_index: 0,
            amount_grains: 100_000,
            is_coinbase: false,
            mature: true,
            spent_in_mempool: false,
        }];
        let before = engine.state.next_change_index;
        let err = engine.send(&dst.address, 20_000, Some(1)).await.unwrap_err();
        assert!(matches!(err, ScrupleError::Crypto(_)));
        assert_eq!(
            engine.state.next_change_index, before,
            "next_change_index must roll back when build_input_specs / signing fails"
        );
    }

    #[tokio::test]
    async fn rejects_server_mismatched_broadcast_txid() {
        struct MismatchedTxidTransport;
        #[async_trait(?Send)]
        impl ScrupleTransport for MismatchedTxidTransport {
            async fn get(&self, _url: &str) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse { status: 404, body: vec![] })
            }
            async fn post_json(&self, _url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
                let v: serde_json::Value = serde_json::from_str(body_json).unwrap();
                let id = v["id"].as_u64().unwrap();
                Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "txid": "ff".repeat(32),
                            "fee": 500,
                            "bytes": 350,
                            "fast_fluff": false
                        }
                    }))
                    .unwrap(),
                })
            }
        }
        let mut engine = ScrupleOnChainEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_mismatch_txid",
            Some("https://electrum.scruple.money"),
            Arc::new(MismatchedTxidTransport),
            Arc::new(MemStorage::default()),
            Arc::new(FixedClock(1_796_500_000)),
        )
        .await
        .unwrap();
        let (rx0, _, _, _) = derive_l1_keypair(&engine.master_seed, Network::Mainnet, 0);
        let (dst, _, _, _) = derive_l1_keypair(&engine.master_seed, Network::Mainnet, 2);
        engine.state.utxos = vec![SpendableUtxo {
            outpoint: crate::onchain::tx::OutPoint { height: 10, tx_index: 0, out_index: 0 },
            txid: "11".repeat(32),
            addr_version: 1,
            addr_hash_hex: rx0.addr_hash_hex,
            hd_index: 0,
            amount_grains: 100_000,
            is_coinbase: false,
            mature: true,
            spent_in_mempool: false,
        }];
        let err = engine.send(&dst.address, 20_000, Some(1)).await.unwrap_err();
        assert!(
            matches!(err, ScrupleError::InvalidResponse(ref m) if m.contains("mismatched txid")),
            "must reject server-mismatched broadcast txid instead of overwriting canonical txid, got: {err:?}"
        );
        // Canonical pending record must NOT be overwritten with the server's fake `ff..ff` txid!
        assert!(!engine.state.pending_outgoing.contains_key(&"ff".repeat(32)));
        assert_eq!(engine.state.pending_outgoing.len(), 1);
    }

    #[tokio::test]
    async fn h4_onchain_subseed_constructors_isolate_keys_and_validate_slot() {
        use crate::ecash::derive_sip0003_sub_seed_token;

        struct IdleTransport;
        #[async_trait(?Send)]
        impl ScrupleTransport for IdleTransport {
            async fn get(&self, _url: &str) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse { status: 404, body: vec![] })
            }
            async fn post_json(&self, _url: &str, _b: &str) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse { status: 404, body: vec![] })
            }
        }

        let parsed = parse_mnemonic_24(GOLDEN_24W).unwrap();
        let root_seed = mnemonic_to_master_seed(&parsed, "");
        let tok1 = derive_sip0003_sub_seed_token(&root_seed, 1).unwrap();

        let storage = Arc::new(MemStorage::default());
        let transport = Arc::new(IdleTransport);
        let clock = Arc::new(FixedClock(1_796_500_000));

        // Slot 0 MUST be rejected.
        assert!(
            ScrupleOnChainEngine::open_from_mnemonic_with_subseed(
                GOLDEN_24W,
                Some(0),
                Network::Mainnet,
                "l1_slot0",
                None,
                Arc::clone(&transport),
                Arc::clone(&storage),
                Arc::clone(&clock),
            )
            .await
            .is_err()
        );

        let mut root = ScrupleOnChainEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "l1_root",
            None,
            Arc::clone(&transport),
            Arc::clone(&storage),
            Arc::clone(&clock),
        )
        .await
        .unwrap();
        let mut sub1_derived = ScrupleOnChainEngine::open_from_mnemonic_with_subseed(
            GOLDEN_24W,
            Some(1),
            Network::Mainnet,
            "l1_sub1_derived",
            None,
            Arc::clone(&transport),
            Arc::clone(&storage),
            Arc::clone(&clock),
        )
        .await
        .unwrap();
        let mut sub1_token = ScrupleOnChainEngine::open_from_sub_seed_token(
            &tok1,
            Network::Mainnet,
            "l1_sub1_token",
            None,
            Arc::clone(&transport),
            Arc::clone(&storage),
            Arc::clone(&clock),
        )
        .await
        .unwrap();
        let mut sub2_derived = ScrupleOnChainEngine::open_from_mnemonic_with_subseed(
            GOLDEN_24W,
            Some(2),
            Network::Mainnet,
            "l1_sub2_derived",
            None,
            Arc::clone(&transport),
            Arc::clone(&storage),
            Arc::clone(&clock),
        )
        .await
        .unwrap();

        assert!(!root.is_sub_seed());
        assert_eq!(root.subseed_index(), None);
        assert!(sub1_derived.is_sub_seed());
        assert_eq!(sub1_derived.subseed_index(), Some(1));
        assert!(sub1_token.is_sub_seed());
        assert_eq!(sub1_token.subseed_index(), Some(1));

        // Token-opened slot 1 MUST match mnemonic-derived slot 1 bit-for-bit,
        // and differ completely from root and slot 2.
        assert_eq!(
            sub1_token.current_receive_address().address,
            sub1_derived.current_receive_address().address
        );
        assert_eq!(
            sub1_token.my_multisig_pubkey_hex(0),
            sub1_derived.my_multisig_pubkey_hex(0)
        );
        assert_ne!(
            root.current_receive_address().address,
            sub1_token.current_receive_address().address
        );
        assert_ne!(
            sub1_token.current_receive_address().address,
            sub2_derived.current_receive_address().address
        );

        // Save and reopen from storage: preserves subseed_index cleanly and rejects reload mismatch.
        sub1_token.save().await.unwrap();
        let reopened = ScrupleOnChainEngine::open_from_sub_seed_token(
            &tok1,
            Network::Mainnet,
            "l1_sub1_token",
            None,
            Arc::clone(&transport),
            Arc::clone(&storage),
            Arc::clone(&clock),
        )
        .await
        .unwrap();
        assert!(reopened.had_existing_vault());
        assert_eq!(reopened.subseed_index(), Some(1));
    }

    #[tokio::test]
    async fn l1_rotating_multisig_advances_receive_and_change_indices_on_sync_and_propose() {
        use crate::onchain::multisig::{pack_pubkey_pool_b64, CosignerRole, MultisigCosigner};
        use scruple_cash_core::multisig_address_hash;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Construct a validated 50-slot rotating 2-of-2 vault with distinct per-slot descriptors
        // (avoids 100 debug-mode SQIsign keygens while exercising full sync/gap/propose logic).
        let pool_len = 50usize;
        let pool_a: Vec<[u8; 83]> = (0..pool_len)
            .map(|i| {
                let mut pk = [0x10u8; 83];
                pk[1] = i as u8;
                pk
            })
            .collect();
        let pool_b: Vec<[u8; 83]> = (0..pool_len)
            .map(|i| {
                let mut pk = [0x20u8; 83];
                pk[1] = i as u8;
                pk
            })
            .collect();
        let id = hex::encode(multisig_address_hash(2, &[pool_a[0], pool_b[0]]).unwrap());
        let vault = MultisigVault {
            id,
            name: "Rotating Vault".into(),
            threshold: 2,
            cosigners: vec![
                MultisigCosigner {
                    label: "Desktop".into(),
                    role: CosignerRole::Desktop,
                    pubkey_hex: hex::encode(pool_a[0]),
                    pubkey_pool_b64: Some(pack_pubkey_pool_b64(&pool_a)),
                    backup_reserve_b64: None,
                },
                MultisigCosigner {
                    label: "Phone".into(),
                    role: CosignerRole::Phone,
                    pubkey_hex: hex::encode(pool_b[0]),
                    pubkey_pool_b64: Some(pack_pubkey_pool_b64(&pool_b)),
                    backup_reserve_b64: None,
                },
            ],
            created_at: 1_796_500_000,
            account: 0,
            next_receive_index: 0,
            next_change_index: 1,
        };
        vault.validate().unwrap();
        let vault_id = vault.id.clone();

        // Mark even index 0 & 2 as spent in history, even index 44 as active UTXO (beyond initial
        // 41-slot gap window to test gap expansion!), and odd index 1 as spent in history!
        let hash_0 = hex::encode(vault.addr_hash_at(0).unwrap());
        let hash_1 = hex::encode(vault.addr_hash_at(1).unwrap());
        let hash_2 = hex::encode(vault.addr_hash_at(2).unwrap());
        let hash_38 = hex::encode(vault.addr_hash_at(38).unwrap());
        let hash_44 = hex::encode(vault.addr_hash_at(44).unwrap());
        let expected_chg_3 = vault.addr_hash_at(3).unwrap();
        let expected_chg_5 = vault.addr_hash_at(5).unwrap();

        struct RotatingVaultTransport {
            seen_hashes: BTreeSet<String>,
            utxo_hash: String,
        }
        #[async_trait(?Send)]
        impl ScrupleTransport for RotatingVaultTransport {
            async fn get(&self, _url: &str) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse { status: 404, body: vec![] })
            }
            async fn post_json(&self, _url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
                let v: serde_json::Value = serde_json::from_str(body_json).unwrap();
                let arr = v.as_array().expect("batched RPC expected");
                let responses: Vec<serde_json::Value> = arr
                    .iter()
                    .map(|req| {
                        let id = req["id"].as_u64().unwrap();
                        let method = req["method"].as_str().unwrap();
                        let addr = req["params"][0].as_str().unwrap().to_ascii_lowercase();
                        let res = match method {
                            "blockchain.address.get_history" => {
                                if self.seen_hashes.contains(&addr) {
                                    json!({"total": 1, "items": [{"tx_hash": "aa".repeat(32), "height": 90, "net_delta": 500_000}]})
                                } else {
                                    json!({"total": 0, "items": []})
                                }
                            }
                            "blockchain.address.listunspent" => {
                                if addr == self.utxo_hash {
                                    json!([{
                                        "tx_hash": "bb".repeat(32),
                                        "height": 100,
                                        "tx_index": 0,
                                        "out_index": 0,
                                        "value": 500_000,
                                        "addr_version": 2,
                                        "is_coinbase": false,
                                        "mature": true,
                                        "spent_in_mempool": false
                                    }])
                                } else {
                                    json!([])
                                }
                            }
                            _ => serde_json::Value::Null,
                        };
                        json!({"jsonrpc": "2.0", "id": id, "result": res})
                    })
                    .collect();
                Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&responses).unwrap(),
                })
            }
        }

        struct FailToggleStorage {
            inner: MemStorage,
            /// When non-zero, decrements on each `save_blob` and fails when it hits `1`.
            fail_on_nth_save: AtomicUsize,
        }
        #[async_trait(?Send)]
        impl ScrupleStorage for FailToggleStorage {
            async fn load_blob(&self, key: &str) -> ScrupleResult<Option<Vec<u8>>> {
                self.inner.load_blob(key).await
            }
            async fn save_blob(&self, key: &str, data: &[u8]) -> ScrupleResult<()> {
                let prev = self.fail_on_nth_save.load(Ordering::SeqCst);
                if prev > 0 {
                    self.fail_on_nth_save.store(prev - 1, Ordering::SeqCst);
                    if prev == 1 {
                        return Err(ScrupleError::Storage("simulated save failure".into()));
                    }
                }
                self.inner.save_blob(key, data).await
            }
            async fn delete_blob(&self, key: &str) -> ScrupleResult<()> {
                self.inner.delete_blob(key).await
            }
        }

        let transport = Arc::new(RotatingVaultTransport {
            seen_hashes: [hash_0, hash_1, hash_2, hash_38, hash_44.clone()]
                .into_iter()
                .collect(),
            utxo_hash: hash_44,
        });
        let storage = Arc::new(FailToggleStorage {
            inner: MemStorage::default(),
            fail_on_nth_save: AtomicUsize::new(0),
        });

        let mut engine = ScrupleOnChainEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_rotating_ms",
            Some("https://electrum.scruple.money"),
            transport,
            Arc::clone(&storage),
            Arc::new(FixedClock(1_796_500_000)),
        )
        .await
        .unwrap();
        engine.state.multisig_vaults.push(vault.clone());

        // 1. sync_multisig_vault expands past initial 41-slot gap window, discovers index 44 UTXO
        //    and index 1 history, advancing next_receive_index -> 46 and next_change_index -> 3!
        let (bal, utxos) = engine.sync_multisig_vault(&vault_id).await.unwrap();
        assert_eq!(bal, 500_000);
        assert_eq!(utxos.len(), 1);
        assert_eq!(utxos[0].hd_index, 44);
        assert_eq!(engine.state.multisig_vaults[0].next_receive_index, 46);
        assert_eq!(engine.state.multisig_vaults[0].next_change_index, 3);
        let summary = &engine.multisig_vault_summaries()[0];
        assert_eq!(
            summary.bech32m_address,
            vault.address_bech32m_at(Network::Mainnet, 46).unwrap(),
            "rotating vault summary must display next unused receive address"
        );

        let dst = engine.current_receive_address().address;

        // 2. First propose_multisig_partial_tx uses change index 3 and advances cursor to 5.
        let (json1, insp1) = engine
            .propose_multisig_partial_tx(&vault_id, &dst, 100_000, Some(1))
            .await
            .unwrap();
        let ptx1 = PartialTx::from_json(&json1).unwrap();
        assert!(insp1.outputs.iter().any(|o| o.is_vault_change));
        assert!(
            ptx1.outputs.iter().any(|o| o.addr_hash == expected_chg_3),
            "first proposal must route change to unused odd index 3"
        );
        assert_eq!(engine.state.multisig_vaults[0].next_change_index, 5);

        // 3. Consecutive second proposal MUST use change index 5 (never reusing index 3) and advance to 7.
        let (json2, _) = engine
            .propose_multisig_partial_tx(&vault_id, &dst, 100_000, Some(1))
            .await
            .unwrap();
        let ptx2 = PartialTx::from_json(&json2).unwrap();
        assert!(
            ptx2.outputs.iter().any(|o| o.addr_hash == expected_chg_5),
            "second consecutive proposal must route change to fresh odd index 5"
        );
        assert_eq!(engine.state.multisig_vaults[0].next_change_index, 7);

        // 4. Error before broadcast/finalization (insufficient funds) MUST NOT advance next_change_index.
        assert!(
            engine
                .propose_multisig_partial_tx(&vault_id, &dst, 900_000, Some(1))
                .await
                .is_err()
        );
        assert_eq!(engine.state.multisig_vaults[0].next_change_index, 7);

        // 5. Persistence failure on the 2nd save (the post-change-bump save after sync_multisig_vault's
        //    1st save succeeds) MUST roll back next_change_index cleanly!
        let prev_before_err = engine.state.multisig_vaults[0].next_change_index;
        storage.fail_on_nth_save.store(2, Ordering::SeqCst);
        assert!(
            engine
                .propose_multisig_partial_tx(&vault_id, &dst, 100_000, Some(1))
                .await
                .is_err()
        );
        assert_eq!(
            engine.state.multisig_vaults[0].next_change_index, prev_before_err,
            "failed post-bump proposal save must roll back next_change_index"
        );
    }

    #[tokio::test]
    async fn p2_31_spv_payment_verification_validates_blake3_header_timestamp() {
        use crate::onchain::tx::{BLOCK_HEADER_BYTES, BLOCK_VERSION};

        fn blake3_domain_test(domain: &[u8], data: &[u8]) -> Hash32 {
            let mut h = blake3::Hasher::new();
            h.update(domain);
            h.update(data);
            *h.finalize().as_bytes()
        }

        fn build_header_json(
            height: u64,
            prev_hash: Hash32,
            merkle_root: Hash32,
            timestamp: u64,
        ) -> (Hash32, serde_json::Value) {
            let bits = 0x1e0f_ffffu32;
            let nonce = 7u64;
            let mut raw = [0u8; BLOCK_HEADER_BYTES];
            raw[0] = BLOCK_VERSION;
            raw[1..33].copy_from_slice(&prev_hash);
            raw[33..65].copy_from_slice(&merkle_root);
            raw[65..73].copy_from_slice(&timestamp.to_le_bytes());
            raw[73..77].copy_from_slice(&bits.to_le_bytes());
            raw[77..85].copy_from_slice(&nonce.to_le_bytes());
            let hash = blake3_domain_test(b"scruple-header-v1", &raw);
            let val = json!({
                "height": height,
                "hash": hex::encode(hash),
                "prev_hash": hex::encode(prev_hash),
                "merkle_root": hex::encode(merkle_root),
                "timestamp": timestamp,
                "target_bits": bits,
                "nonce": nonce,
                "hex": hex::encode(raw),
            });
            (hash, val)
        }

        let m = parse_mnemonic_24(GOLDEN_24W).unwrap();
        let seed = mnemonic_to_master_seed(&m, "");
        let (in_pk, in_sk) = generate_keypair_from_seed(derive_child_seed(&seed, 0));
        let in_hash = address_hash_from_pubkey(&in_pk);
        let (dst_addr, _, _, dst_hash) = derive_l1_keypair(&seed, Network::Mainnet, 1);

        let utxo = Utxo {
            txid: [0x21u8; 32],
            output: Output {
                addr_version: ADDR_VERSION_SQISIGN_L1,
                addr_hash: in_hash,
                amount: 100_000,
            },
            is_coinbase: false,
        };
        let (tx, _fee) = build_and_sign_single_sig_tx(
            vec![SingleSigInputSpec {
                outpoint: OutPoint {
                    height: 10,
                    tx_index: 1,
                    out_index: 0,
                },
                utxo,
                pubkey: in_pk,
                secret_key: zeroize::Zeroizing::new(in_sk.to_vec()),
            }],
            vec![Output {
                addr_version: ADDR_VERSION_SQISIGN_L1,
                addr_hash: dst_hash,
                amount: 95_000,
            }],
        )
        .unwrap();
        let txid = tx.txid();
        let txid_hex = hex::encode(txid);
        let raw_hex = hex::encode(tx.to_bytes());

        // Single-tx dual-root Merkle commitment.
        let leaf = blake3_domain_test(b"scruple-merkle-leaf", &txid);
        let wt_root = [0x33u8; 32];
        let mut combined = [0u8; 64];
        combined[..32].copy_from_slice(&leaf);
        combined[32..].copy_from_slice(&wt_root);
        let merkle_root = blake3_domain_test(b"scruple-block-root-v1", &combined);

        let now = 1_796_500_000u64;
        // Scenario state: (block_header_timestamp, verbose_tx_timestamp)
        let scenario: Arc<Mutex<(u64, Option<i64>)>> =
            Arc::new(Mutex::new((now - 3_600, None)));

        struct SpvTimestampTransport {
            txid_hex: String,
            raw_hex: String,
            merkle_root: Hash32,
            wt_root: Hash32,
            scenario: Arc<Mutex<(u64, Option<i64>)>>,
        }

        #[async_trait(?Send)]
        impl ScrupleTransport for SpvTimestampTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                if url.ends_with("/health") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: br#"{"height":105,"tip_hash":"abcd","mempool_txs":0}"#.to_vec(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    body: Vec::new(),
                })
            }

            async fn post_json(
                &self,
                _url: &str,
                body_json: &str,
            ) -> Result<HttpResponse, TransportError> {
                let v: serde_json::Value = serde_json::from_str(body_json).unwrap();
                let id = v["id"].as_u64().unwrap();
                let method = v["method"].as_str().unwrap();
                let (block_ts, vtx_ts) = *self.scenario.lock().unwrap();
                let (parent_hash, parent_json) =
                    build_header_json(99, [0xaa; 32], [0xbb; 32], block_ts.saturating_sub(60));
                let (child_hash, child_json) =
                    build_header_json(100, parent_hash, self.merkle_root, block_ts);
                let result = match method {
                    "server.features" => json!({
                        "network": "mainnet",
                        "genesis_hash": hex::encode(expected_genesis_hash(Network::Mainnet)),
                        "coinbase_maturity": 24,
                        "dust_floor": 5000,
                        "min_relay_fee_per_byte": 1
                    }),
                    "blockchain.transaction.get" => json!({
                        "txid": self.txid_hex,
                        "block_hash": hex::encode(child_hash),
                        "block_height": 100,
                        "confirmations": 6,
                        "double_spend_detected": false,
                        "status": "confirmed",
                        "timestamp": vtx_ts,
                        "hex": self.raw_hex,
                        "outputs": []
                    }),
                    "blockchain.transaction.get_merkle" => json!({
                        "block_height": 100,
                        "pos": 0,
                        "tx_branch": [],
                        "wt_root": hex::encode(self.wt_root),
                    }),
                    "blockchain.block.header" => {
                        let h = v["params"][0].as_u64().unwrap();
                        if h == 99 { parent_json } else { child_json }
                    }
                    _ => serde_json::Value::Null,
                };
                Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": result
                    }))
                    .unwrap(),
                })
            }
        }

        let engine = ScrupleOnChainEngine::open_from_mnemonic(
            GOLDEN_24W,
            Network::Mainnet,
            "test_p2_31_spv_header_ts",
            Some("https://electrum.scruple.money"),
            Arc::new(SpvTimestampTransport {
                txid_hex: txid_hex.clone(),
                raw_hex,
                merkle_root,
                wt_root,
                scenario: Arc::clone(&scenario),
            }),
            Arc::new(MemStorage::default()),
            Arc::new(FixedClock(now)),
        )
        .await
        .unwrap();

        // 1. Old confirmed block with omitted `vtx.timestamp` MUST be rejected via header.timestamp.
        *scenario.lock().unwrap() = (now - 3_600, None);
        let err_omitted = engine
            .verify_payment_detailed_strict(
                &txid_hex,
                &dst_addr.address,
                95_000,
                true,
                Some(now as i64),
                &[],
            )
            .await
            .unwrap_err();
        assert!(
            err_omitted.to_string().contains("replay rejected"),
            "omitted vtx.timestamp must not bypass replay check: {err_omitted}"
        );

        // 2. Old confirmed block with spoofed recent `vtx.timestamp` MUST be rejected on header mismatch.
        *scenario.lock().unwrap() = (now - 3_600, Some(now as i64));
        let err_spoofed = engine
            .verify_payment_detailed_strict(
                &txid_hex,
                &dst_addr.address,
                95_000,
                true,
                Some(now as i64),
                &[],
            )
            .await
            .unwrap_err();
        assert!(
            err_spoofed
                .to_string()
                .contains("disagrees with BLAKE3-verified block header timestamp"),
            "spoofed vtx.timestamp must fail cross-check: {err_spoofed}"
        );

        // 3. Wildly future header timestamp (> now + MAX_FUTURE_BLOCK_TIME) MUST be rejected.
        *scenario.lock().unwrap() = (now + MAX_FUTURE_BLOCK_TIME + 60, None);
        let err_future = engine
            .verify_payment_detailed_strict(
                &txid_hex,
                &dst_addr.address,
                95_000,
                true,
                Some(now as i64),
                &[],
            )
            .await
            .unwrap_err();
        assert!(
            err_future.to_string().contains("future timestamp"),
            "future header timestamp must be rejected: {err_future}"
        );

        // 4. Valid current BLAKE3-verified header timestamp with matching vtx.timestamp succeeds.
        *scenario.lock().unwrap() = (now, Some(now as i64));
        let ok = engine
            .verify_payment_detailed_strict(
                &txid_hex,
                &dst_addr.address,
                95_000,
                true,
                Some(now as i64),
                &[],
            )
            .await
            .unwrap()
            .expect("valid SPV payment should verify");
        assert!(ok.spv_merkle_verified);
        assert!(ok.confirmed);
        assert_eq!(ok.paid_grains, 95_000);
    }
}
