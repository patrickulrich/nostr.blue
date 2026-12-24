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
    AddressHistoryEntry, ChainTipInfo, DoubleSpendProofSummary, ElectrumClient,
};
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
    /// Latest active 0-conf double-spend fraud proofs.
    pub dsproofs: Vec<DoubleSpendProofSummary>,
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
        let dsproofs = client.get_double_spend_proofs().await.unwrap_or_default();

        // Prune confirmed txs from pending_outgoing.
        let confirmed_txids: BTreeSet<&str> = history
            .iter()
            .filter(|h| h.confirmed)
            .map(|h| h.txid.as_str())
            .collect();
        self.state
            .pending_outgoing
            .retain(|txid, _| !confirmed_txids.contains(txid.as_str()));

        // Prune frozen_outpoints that are no longer in the UTXO set.
        let live_keys: BTreeSet<String> = utxos.iter().map(|u| outpoint_key(&u.outpoint)).collect();
        self.state
            .frozen_outpoints
            .retain(|k| live_keys.contains(k));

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
        self.state.dsproofs = dsproofs;
        self.state.last_sync_secs = self.clock.now_secs();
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
        let sel = select_coins(
            &self.state.utxos,
            &self.state.frozen_outpoints,
            &[amount_grains],
            fee_rate,
            dust,
        )?;
        self.sign_and_broadcast_selection(dst_ver, dst_hash, sel)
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
        self.sign_and_broadcast_selection(dst_ver, dst_hash, sel)
            .await
    }

    async fn sign_and_broadcast_selection(
        &mut self,
        dst_ver: u8,
        dst_hash: Hash32,
        sel: crate::onchain::coin_selection::CoinSelectionResult,
    ) -> ScrupleResult<OnChainSendResult> {
        let mut outputs = vec![Output {
            addr_version: dst_ver,
            addr_hash: dst_hash,
            amount: sel.total_output,
        }];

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
            return Err(ScrupleError::InvalidArgument(format!(
                "serialized transaction size {} exceeds MAX_TX_SIZE ({})",
                raw_bytes.len(),
                crate::onchain::tx::MAX_TX_SIZE
            )));
        }
        let min_required_fee = (raw_bytes.len() as u64).saturating_mul(self.min_fee_rate());
        if actual_fee < min_required_fee {
            return Err(ScrupleError::InvalidArgument(format!(
                "signed transaction fee {actual_fee} grains is below min relay fee {min_required_fee} grains for {} bytes",
                raw_bytes.len()
            )));
        }
        let raw_tx_hex = hex::encode(&raw_bytes);
        let expected_txid = hex::encode(tx.txid());

        let client = self.electrum();
        let broadcast_txid = client.broadcast_transaction(&raw_tx_hex, false).await?;
        let txid = if broadcast_txid.len() == 64 {
            broadcast_txid.to_ascii_lowercase()
        } else {
            expected_txid
        };

        // Mark spent UTXOs as spent_in_mempool optimistically and track pending tx for RBF.
        let spent_keys: BTreeSet<String> = sel
            .selected
            .iter()
            .map(|u| outpoint_key(&u.outpoint))
            .collect();
        for u in &mut self.state.utxos {
            if spent_keys.contains(&outpoint_key(&u.outpoint)) {
                u.spent_in_mempool = true;
            }
        }
        self.state.pending_outgoing.insert(
            txid.clone(),
            PendingBroadcastTx {
                txid: txid.clone(),
                raw_tx_hex: raw_tx_hex.clone(),
                inputs: sel.selected,
                change_hd_index,
                change_addr_hash_hex,
                fee_grains: actual_fee,
                created_at_secs: self.clock.now_secs(),
            },
        );
        self.save().await?;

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
        let new_txid = self
            .electrum()
            .bump_transaction(&bump_hex)
            .await?
            .to_ascii_lowercase();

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

        self.state.pending_outgoing.remove(&norm_id);
        self.state.pending_outgoing.insert(
            new_txid.clone(),
            PendingBroadcastTx {
                txid: new_txid.clone(),
                raw_tx_hex: new_raw_tx_hex.clone(),
                inputs: pending.inputs,
                change_hd_index: if new_change > 0 { Some(change_idx) } else { None },
                change_addr_hash_hex: if new_change > 0 {
                    pending.change_addr_hash_hex
                } else {
                    None
                },
                fee_grains: new_fee,
                created_at_secs: self.clock.now_secs(),
            },
        );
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
    /// to `expected_address` (used by Marketplace merchants verifying Kind-17 L1 payment receipts).
    ///
    /// Returns `Ok(Some((paid_grains, confirmed)))` when verified, or `Ok(None)` if not found / insufficient.
    pub async fn verify_payment_to_address(
        &self,
        txid: &str,
        expected_address: &str,
        min_amount_grains: u64,
    ) -> ScrupleResult<Option<(u64, bool)>> {
        let (expected_ver, expected_hash) =
            parse_bech32m_for_network(expected_address, self.state.network)?;
        let client = self.electrum();
        let Some(raw_hex) = client.get_raw_transaction(txid.trim()).await? else {
            return Ok(None);
        };
        let raw_bytes = hex::decode(raw_hex.trim())
            .map_err(|e| ScrupleError::InvalidResponse(format!("invalid tx hex: {e}")))?;
        let tx = Transaction::from_bytes(&raw_bytes).map_err(ScrupleError::InvalidResponse)?;
        let actual_txid = hex::encode(tx.txid());
        if !actual_txid.eq_ignore_ascii_case(txid.trim()) {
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
        if paid < min_amount_grains {
            return Ok(None);
        }
        let hist = client
            .get_address_history(&[hex::encode(expected_hash)], 50, 0)
            .await
            .unwrap_or_default();
        let confirmed = hist
            .iter()
            .find(|h| h.txid.eq_ignore_ascii_case(&actual_txid))
            .map(|h| h.confirmed)
            .unwrap_or(false);
        Ok(Some((paid, confirmed)))
    }
}
