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
    ADDR_VERSION_SQISIGN_L1,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::crypto_envelope::{open_json, seal_json};
use crate::error::{ScrupleError, ScrupleResult};
use crate::onchain::coin_selection::{
    outpoint_key, select_coins, select_coins_send_max, SpendableUtxo,
};
use crate::onchain::electrum::{
    is_definite_broadcast_rejection, verify_tx_merkle_inclusion, AddressHistoryEntry, ChainTipInfo,
    DoubleSpendProofSummary, ElectrumClient, L1PaymentVerification,
};
use crate::onchain::fees::FeeRatePresets;
use crate::onchain::hd::{derive_l1_keypair, DerivedL1Address, HD_GAP_LIMIT};
use crate::onchain::tx::{
    build_and_sign_rbf_bump, build_and_sign_single_sig_tx, Output, SingleSigInputSpec, Transaction,
    Utxo,
};
use crate::traits::{ScrupleClock, ScrupleStorage, ScrupleTransport};
use crate::{DEFAULT_ELECTRUM_URL, L1_DUST_FLOOR_GRAINS, MIN_RELAY_FEE_PER_BYTE};

const ONCHAIN_STORAGE_DOMAIN: &str = "onchain_state_v1";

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
    /// Live `Eco / Normal / Priority` fee-rate presets fetched from Electrum.
    #[serde(default)]
    pub fee_presets: FeeRatePresets,
    /// Last known chain tip metadata.
    pub chain_tip: Option<ChainTipInfo>,
    /// Last successful Electrum sync timestamp (Unix seconds).
    pub last_sync_secs: u64,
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
            fee_presets: FeeRatePresets::default(),
            chain_tip: None,
            last_sync_secs: 0,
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
    storage_key: String,
    state: OnChainWalletState,
    transport: Arc<T>,
    storage: Arc<S>,
    clock: Arc<C>,
}

impl<T, S, C> ScrupleOnChainEngine<T, S, C>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    C: ScrupleClock,
{
    /// Open or initialize the encrypted Scruple L1 on-chain wallet from a 24-word BIP-39 phrase.
    pub async fn open_from_mnemonic(
        mnemonic_24: &str,
        network: Network,
        storage_key: impl Into<String>,
        electrum_url: Option<&str>,
        transport: Arc<T>,
        storage: Arc<S>,
        clock: Arc<C>,
    ) -> ScrupleResult<Self> {
        let parsed = parse_mnemonic_24(mnemonic_24)
            .map_err(|e| ScrupleError::InvalidArgument(format!("invalid 24-word mnemonic: {e}")))?;
        let master_seed = mnemonic_to_master_seed(&parsed, "");
        let storage_key = storage_key.into();

        let mut state = match storage.load_blob(&storage_key).await? {
            Some(blob) => open_json::<OnChainWalletState>(&master_seed, ONCHAIN_STORAGE_DOMAIN, &blob)?,
            None => OnChainWalletState::new(
                network,
                electrum_url.unwrap_or(DEFAULT_ELECTRUM_URL),
            ),
        };
        if let Some(url) = electrum_url
            && !url.trim().is_empty()
        {
            state.electrum_url = url.trim().trim_end_matches('/').to_string();
        }

        let mut engine = Self {
            master_seed,
            storage_key,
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
        let trimmed = url.trim().trim_end_matches('/');
        let allowed = if trimmed.starts_with("https://") {
            true
        } else if let Some(rest) = trimmed.strip_prefix("http://") {
            let authority = rest.split('/').next().unwrap_or("");
            let host = if authority.starts_with('[') {
                authority
                    .split(']')
                    .next()
                    .map(|s| s.trim_start_matches('['))
                    .unwrap_or("")
            } else {
                authority.split(':').next().unwrap_or("")
            };
            let h = host.to_ascii_lowercase();
            h == "localhost" || h == "127.0.0.1" || h == "::1" || h.ends_with(".onion")
        } else {
            false
        };
        if !allowed {
            return Err(ScrupleError::InvalidArgument(
                "Electrum URL must use https:// (http:// is allowed only for loopback or .onion)"
                    .into(),
            ));
        }
        self.state.electrum_url = trimmed.to_string();
        self.save().await
    }

    pub async fn save(&self) -> ScrupleResult<()> {
        let blob = seal_json(&self.master_seed, ONCHAIN_STORAGE_DOMAIN, &self.state)?;
        self.storage.save_blob(&self.storage_key, &blob).await
    }

    fn electrum(&self) -> ElectrumClient<T> {
        ElectrumClient::new(
            self.state.electrum_url.clone(),
            Some(self.state.network),
            Arc::clone(&self.transport),
        )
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

    /// Escape hatch: clear a stale or evicted unconfirmed `pending_outgoing` transaction
    /// locally and unlock its `spent_in_mempool` UTXOs. Note: this only releases local locks;
    /// if the transaction confirms later on-chain, the next sync reconciles it automatically.
    pub async fn clear_stale_pending(&mut self, txid: &str) -> ScrupleResult<bool> {
        let norm = txid.trim().to_ascii_lowercase();
        if self.state.pending_outgoing.remove(&norm).is_none() {
            return Ok(false);
        }
        let still_locked: BTreeSet<String> = self
            .state
            .pending_outgoing
            .values()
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

    /// Return all active derived address hashes (hex) for Electrum WS push subscriptions.
    pub fn active_addr_hashes(&self) -> Vec<String> {
        self.state
            .derived_addresses
            .values()
            .map(|a| a.addr_hash_hex.clone())
            .collect()
    }

    /// Run a full gap-20 HD discovery sync against `scruple-electrum`:
    /// 1. Validates `server.features` network & fetches chain tip info
    /// 2. Scans even receive & odd change chains in gap-20 batches until 20 consecutive unused
    /// 3. Refreshes all UTXOs, deduplicated transaction history, and 0-conf DSProofs
    /// 4. Prunes confirmed transactions from `pending_outgoing`
    pub async fn sync(&mut self) -> ScrupleResult<L1BalanceSummary> {
        let client = self.electrum();
        let tip = client.get_chain_info().await?;
        self.state.chain_tip = Some(tip);

        // Gap-20 discovery on receive (even: 0, 2, 4...) and change (odd: 1, 3, 5...) chains.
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

        let all_addrs: Vec<(String, u32)> = self
            .state
            .derived_addresses
            .values()
            .map(|a| (a.addr_hash_hex.clone(), a.index))
            .collect();
        let all_hashes: Vec<String> = all_addrs.iter().map(|(h, _)| h.clone()).collect();

        let utxos = client.get_utxos(&all_addrs).await?;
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

        // Reconcile `pending_outgoing`:
        // 1. Confirmed on-chain -> prune.
        // 2. Any spent input disappeared from `listunspent` (spent by confirmed/RBF tx) -> prune.
        // 3. Check mempool presence via `get_transaction_verbose`:
        //    - Present -> reset `missing_mempool_syncs = 0`.
        //    - Not found (`-32001`) -> increment `missing_mempool_syncs`; if missing >= 2 syncs
        //      and older than 120s, auto-prune so evicted txs never freeze UTXOs forever!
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

        // Preserve local `spent_in_mempool` flags for inputs referenced by still-unconfirmed
        // `pending_outgoing` transactions so a lagging Electrum server cannot cause double-spends.
        let mut utxos = utxos;
        let pending_spent_keys: BTreeSet<String> = self
            .state
            .pending_outgoing
            .values()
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

    /// Estimate fee & byte size for sending `amount_grains` (or `None` for send-max).
    pub async fn estimate_send_fee(
        &self,
        amount_grains: Option<u64>,
        fee_rate_override: Option<u64>,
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
        let sel = match amount_grains {
            Some(amt) => select_coins(
                &self.state.utxos,
                &self.state.frozen_outpoints,
                &[amt],
                fee_rate,
                dust,
            )?,
            None => select_coins_send_max(
                &self.state.utxos,
                &self.state.frozen_outpoints,
                fee_rate,
                dust,
            )?,
        };
        Ok(L1FeeEstimate {
            fee_grains: sel.fee_grains,
            fee_rate_per_byte: fee_rate,
            estimated_bytes: sel.estimated_bytes,
            input_count: sel.selected.len(),
            change_grains: sel.change_grains,
            sendable_amount_grains: sel.total_output,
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

    /// Sweep all mature, unfrozen L1 UTXOs to `recipient_address`.
    pub async fn send_max(
        &mut self,
        recipient_address: &str,
        fee_rate_override: Option<u64>,
    ) -> ScrupleResult<OnChainSendResult> {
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
        let sel = select_coins_send_max(
            &self.state.utxos,
            &self.state.frozen_outpoints,
            fee_rate,
            dust,
        )?;
        self.sign_and_broadcast_selection(
            vec![(dst_ver, dst_hash, sel.total_output, recipient_address.to_string())],
            sel,
            false,
        )
        .await
    }

    /// Send L1 Scruple to one recipient with explicit `fast_fluff` instant-0-conf option.
    pub async fn send_with_options(
        &mut self,
        recipient_address: &str,
        amount_grains: u64,
        fee_rate_override: Option<u64>,
        fast_fluff: bool,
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
        let sel = select_coins(
            &self.state.utxos,
            &self.state.frozen_outpoints,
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

        let input_specs = self.build_input_specs(&sel.selected)?;
        let (tx, actual_fee) = build_and_sign_single_sig_tx(input_specs, outputs)
            .map_err(ScrupleError::Crypto)?;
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
                }
                return Err(err);
            }
        };

        let txid = if broadcast.txid.len() == 64 {
            broadcast.txid
        } else {
            expected_txid.clone()
        };
        if txid != expected_txid
            && let Some(mut entry) = self.state.pending_outgoing.remove(&expected_txid)
        {
            entry.txid = txid.clone();
            self.state.pending_outgoing.insert(txid.clone(), entry);
            self.save().await?;
        }

        Ok(OnChainSendResult {
            txid,
            amount_grains: sel.total_output,
            fee_grains: actual_fee,
            change_grains: sel.change_grains,
            raw_tx_hex,
        })
    }

    fn build_input_specs(&self, utxos: &[SpendableUtxo]) -> ScrupleResult<Vec<SingleSigInputSpec>> {
        let mut specs = Vec::with_capacity(utxos.len());
        for u in utxos {
            let (_, pk, sk, addr_hash) =
                derive_l1_keypair(&self.master_seed, self.state.network, u.hd_index);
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
                secret_key: sk.to_vec(),
            });
        }
        Ok(specs)
    }

    /// Execute an Ownership-Proven FSS-RBF fee bump (`blockchain.transaction.bump`) on a
    /// pending unconfirmed transaction broadcast by this wallet.
    pub async fn bump_tx_fee(
        &mut self,
        old_txid: &str,
        additional_fee_grains: u64,
    ) -> ScrupleResult<OnChainSendResult> {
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
        let change_idx = pending.change_hd_index.ok_or_else(|| {
            ScrupleError::InvalidArgument(
                "transaction has no change output available to shrink for FSS-RBF".into(),
            )
        })?;
        let old_bytes = hex::decode(&pending.raw_tx_hex)
            .map_err(|e| ScrupleError::Crypto(format!("decode pending raw tx: {e}")))?;
        let old_tx = Transaction::from_bytes(&old_bytes).map_err(ScrupleError::Crypto)?;

        let (_, chg_pk, chg_sk, chg_hash) =
            derive_l1_keypair(&self.master_seed, self.state.network, change_idx);
        let input_specs = self.build_input_specs(&pending.inputs)?;

        let (bump, new_fee) = build_and_sign_rbf_bump(
            &old_tx,
            input_specs,
            chg_hash,
            chg_pk,
            &chg_sk,
            additional_fee_grains,
            self.dust_floor(),
        )
        .map_err(ScrupleError::Crypto)?;

        let bump_hex = hex::encode(bump.to_bytes());
        let new_raw_tx_hex = hex::encode(bump.tx.to_bytes());
        let expected_new_txid = hex::encode(bump.tx.txid());

        let new_change = bump
            .tx
            .outputs
            .iter()
            .find(|o| o.addr_version == ADDR_VERSION_SQISIGN_L1 && o.addr_hash == chg_hash)
            .map(|o| o.amount)
            .unwrap_or(0);
        let sent_amount: u64 = bump
            .tx
            .outputs
            .iter()
            .filter(|o| !(o.addr_version == ADDR_VERSION_SQISIGN_L1 && o.addr_hash == chg_hash))
            .map(|o| o.amount)
            .sum();

        // Write-ahead track the replacement txid before broadcasting the RBF bump.
        let replacement_record = PendingBroadcastTx {
            txid: expected_new_txid.clone(),
            raw_tx_hex: new_raw_tx_hex.clone(),
            inputs: pending.inputs.clone(),
            change_hd_index: if new_change > 0 { Some(change_idx) } else { None },
            change_addr_hash_hex: if new_change > 0 {
                pending.change_addr_hash_hex.clone()
            } else {
                None
            },
            fee_grains: new_fee,
            created_at_secs: self.clock.now_secs(),
            missing_mempool_syncs: 0,
            fast_fluff: pending.fast_fluff,
            recipient_addresses: pending.recipient_addresses.clone(),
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
                    let _ = self.save().await;
                }
                return Err(err);
            }
        };

        let new_txid = if bump_res.txid.len() == 64 {
            bump_res.txid
        } else {
            expected_new_txid.clone()
        };
        self.state.pending_outgoing.remove(&norm_id);
        for replaced in &bump_res.replaced_txids {
            self.state
                .pending_outgoing
                .remove(&replaced.to_ascii_lowercase());
        }
        if new_txid != expected_new_txid
            && let Some(mut rec) = self.state.pending_outgoing.remove(&expected_new_txid)
        {
            rec.txid = new_txid.clone();
            self.state.pending_outgoing.insert(new_txid.clone(), rec);
        }
        self.save().await?;

        Ok(OnChainSendResult {
            txid: new_txid,
            amount_grains: sent_amount,
            fee_grains: new_fee,
            change_grains: new_change,
            raw_tx_hex: new_raw_tx_hex,
        })
    }

    /// Verify on-chain via `scruple-electrum` that `txid` pays at least `min_amount_grains`
    /// to `expected_address`, failing closed on 0-conf whenever `double_spend_detected` is true.
    ///
    /// Returns `Ok(Some((paid_grains, confirmed)))` when verified, or `Ok(None)` if not found / insufficient.
    pub async fn verify_payment_to_address(
        &self,
        txid: &str,
        expected_address: &str,
        min_amount_grains: u64,
    ) -> ScrupleResult<Option<(u64, bool)>> {
        let Some(detail) = self
            .verify_payment_detailed(txid, expected_address, min_amount_grains, false)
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
        let (expected_ver, expected_hash) =
            parse_bech32m_for_network(expected_address, self.state.network)?;
        let expected_hash_hex = hex::encode(expected_hash);
        let client = self.electrum();
        let trimmed_txid = txid.trim().to_ascii_lowercase();

        // Fetch verbose tx for confirmation depth & 0-conf double_spend_detected status.
        let verbose_opt = client.get_transaction_verbose(&trimmed_txid).await?;
        let (paid_grains, confirmations, double_spend_detected, block_height) =
            if let Some(vtx) = verbose_opt {
                let paid: u64 = vtx
                    .outputs
                    .iter()
                    .filter(|o| {
                        (o.addr_version == 0 || o.addr_version == expected_ver)
                            && o.addr_hash.trim().eq_ignore_ascii_case(&expected_hash_hex)
                    })
                    .map(|o| o.amount)
                    .sum();
                (
                    paid,
                    vtx.confirmations,
                    vtx.double_spend_detected,
                    vtx.block_height,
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
                    .sum();
                (paid, 0, false, None)
            };

        if paid_grains < min_amount_grains {
            return Ok(None);
        }
        let confirmed = confirmations > 0;
        let mut spv_merkle_verified = false;
        if verify_spv_merkle
            && confirmed
            && let Some(height) = block_height
        {
            let proof = client.get_transaction_merkle(&trimmed_txid, height).await?;
            let header = client.get_block_header(height).await?;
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
}
