//! Encrypted Bitcoin Cash wallet state & high-level engine (`BchWalletEngine`).
//!
//! Guarantees:
//! - Encrypted hydration from `NBB1` (ChaCha20-Poly1305) immediately on load
//! - Atomic `sync()`: commits new UTXO state ONLY when all Fulcrum batches succeed
//! - Defense-in-depth CashTokens quarantine (`token_data` AND raw `scriptPubKey[0] == 0xef`)
//! - Write-ahead pending spend locks + synthetic 0-conf HD change materialization for instant
//!   chained tipping + 1x safe refresh-and-retry strictly on definite pre-mempool conflicts
//! - Local-only encrypted `tx_memos` and `utxo_labels` (never published on Nostr)

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use nostrblue_protocol::bch_tips::{
    parse_cashaddr_with_default_network, BCH_DUST_FLOOR_SATS,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::coin_selection::{
    estimate_tx_bytes, outpoint_key, select_coins, select_coins_for_consolidation,
    select_coins_send_max, validate_fee_ceiling, SpendableUtxo, DEFAULT_MIN_FEE_PER_BYTE,
    MAINNET_COINBASE_MATURITY, MAX_CONSOLIDATION_INPUTS, MAX_SAFE_FEE_PER_BYTE,
    P2PKH_COMPRESSED_INPUT_BYTES, P2PKH_UNCOMPRESSED_INPUT_BYTES,
    UTXO_CONSOLIDATION_HINT_THRESHOLD,
};
use crate::crypto_envelope::{open_json, seal_json};
use crate::error::{BchError, BchResult};
use crate::fulcrum::{
    verify_spv_merkle_inclusion, BchDsProof, BlockHeaderInfo, FulcrumClient,
    CURATED_FULCRUM_MAINNET_SERVERS,
};
use crate::hd::{
    decode_wif, derive_account_xpub, derive_bch_address, derive_bch_signing_key, mnemonic_to_seed,
    BchChain, BchDerivationScheme, BchNetwork, DerivedBchAddress, HD_GAP_LIMIT,
};
use crate::traits::{BchClock, BchFulcrumTransport, BchStorage};
use crate::tx::{
    build_and_sign_p2pkh_tx, encode_op_return_script, strip_cashtokens_prefix, ParsedRawTx,
    SigningInputSpec, TxOutputSpec,
};

const BCH_STORAGE_DOMAIN: &str = "bch_state_v1";
const MAX_TX_CACHE_ENTRIES: usize = 2_000;
const MAX_HEADER_CACHE_ENTRIES: usize = 1_000;
const MAX_SYNTHETIC_MISSING_SYNCS: u32 = 3;

pub use nostrblue_protocol::bch_types::{
    BchBalanceSummary, BchFeeEstimate, BchHistoryEntry, BchOutputRecipient,
    BchPaymentVerification, BchProjectedSnapshot, BchSendResult, PendingBroadcastBchTx,
    PendingTxStatus, StrandedTipReceipt,
};

/// Persisted encrypted Bitcoin Cash wallet state (sealed inside `NBB1`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BchWalletState {
    pub version: u32,
    pub network: BchNetwork,
    pub server_url: String,
    /// Next unused external receive index (`m/44'/145'/0'/0/{index}`).
    pub next_receive_index: u32,
    /// Next unused internal change index (`m/44'/145'/0'/1/{index}`).
    pub next_change_index: u32,
    /// External receive index currently advertised on Nostr (`kind:10133` / `30078` / `0`).
    pub published_tip_index: u32,
    /// Derived public addresses (receive + change) up through gap limit.
    pub derived_addresses: Vec<DerivedBchAddress>,
    /// Latest synced UTXO set (plus synthetic 0-conf change outputs until indexed).
    pub utxos: Vec<SpendableUtxo>,
    /// Write-ahead locked outpoints `"<txid>:<vout>"` to prevent rapid-send mempool conflicts.
    #[serde(default)]
    pub pending_spent_outpoints: BTreeSet<String>,
    /// Locally broadcast outgoing transactions awaiting Fulcrum confirmation/indexing.
    #[serde(default)]
    pub pending_outgoing: BTreeMap<String, PendingBroadcastBchTx>,
    /// Recently broadcast incoming sweep UTXOs preserved across pre-index syncs until Fulcrum indexes them.
    #[serde(default)]
    pub pending_sweeps: BTreeMap<String, (SpendableUtxo, u32)>,
    /// Cached parsed raw transactions keyed by lowercase 64-hex txid (bounded at 2,000).
    #[serde(default)]
    pub tx_cache: BTreeMap<String, ParsedRawTx>,
    /// Cached decoded 80-byte block headers keyed by block height (bounded at 1,000).
    #[serde(default)]
    pub block_headers: BTreeMap<u64, BlockHeaderInfo>,
    /// User-frozen outpoint keys `"<txid>:<vout>"`.
    #[serde(default)]
    pub frozen_outpoints: BTreeSet<String>,
    /// Strictly local encrypted labels keyed by outpoint `"<txid>:<vout>"`.
    #[serde(default)]
    pub utxo_labels: BTreeMap<String, String>,
    /// Strictly local encrypted send/receive memos keyed by txid (NEVER published on Nostr).
    #[serde(default)]
    pub tx_memos: BTreeMap<String, String>,
    /// Deduplicated transaction history (newest-first).
    #[serde(default)]
    pub history: Vec<BchHistoryEntry>,
    /// Active 0-conf Double-Spend Proofs affecting this wallet's transactions.
    #[serde(default)]
    pub dsproofs: Vec<BchDsProof>,
    /// Tips broadcast on-chain whose Nostr receipt still needs retry.
    #[serde(default)]
    pub stranded_receipts: Vec<StrandedTipReceipt>,
    pub chain_tip: u64,
    pub fee_rate_sat_per_byte: u64,
    pub last_sync_secs: u64,
}

impl BchWalletState {
    pub fn new(network: BchNetwork, server_url: impl Into<String>) -> Self {
        Self {
            version: 1,
            network,
            server_url: server_url.into(),
            next_receive_index: 0,
            next_change_index: 0,
            published_tip_index: 0,
            derived_addresses: Vec::new(),
            utxos: Vec::new(),
            pending_spent_outpoints: BTreeSet::new(),
            pending_outgoing: BTreeMap::new(),
            pending_sweeps: BTreeMap::new(),
            tx_cache: BTreeMap::new(),
            block_headers: BTreeMap::new(),
            frozen_outpoints: BTreeSet::new(),
            utxo_labels: BTreeMap::new(),
            tx_memos: BTreeMap::new(),
            history: Vec::new(),
            dsproofs: Vec::new(),
            stranded_receipts: Vec::new(),
            chain_tip: 0,
            fee_rate_sat_per_byte: DEFAULT_MIN_FEE_PER_BYTE,
            last_sync_secs: 0,
        }
    }

    /// Compute the current balance breakdown cleanly separating spendable, frozen,
    /// CashTokens-quarantined, and pending outgoing satoshis.
    pub fn balance_summary(&self) -> BchBalanceSummary {
        let mut confirmed_spendable = 0u64;
        let mut unconfirmed_spendable = 0u64;
        let mut frozen_sats = 0u64;
        let mut cashtokens_sats = 0u64;
        let mut cashtokens_count = 0usize;
        let mut spendable_count = 0usize;

        for u in &self.utxos {
            let key = u.outpoint_key();
            if self.pending_spent_outpoints.contains(&key) {
                continue;
            }
            if u.has_cashtokens {
                cashtokens_sats = cashtokens_sats.saturating_add(u.value_sats);
                cashtokens_count += 1;
                continue;
            }
            if self.frozen_outpoints.contains(&key) {
                frozen_sats = frozen_sats.saturating_add(u.value_sats);
                continue;
            }
            if !u.is_mature(self.chain_tip) {
                continue;
            }
            spendable_count += 1;
            if u.is_confirmed() {
                confirmed_spendable = confirmed_spendable.saturating_add(u.value_sats);
            } else {
                unconfirmed_spendable = unconfirmed_spendable.saturating_add(u.value_sats);
            }
        }

        let spendable_sats = confirmed_spendable.saturating_add(unconfirmed_spendable);
        let pending_outgoing_sats: u64 = self.pending_outgoing.values().fold(0u64, |acc, p| {
            acc.saturating_add(p.amount_sats).saturating_add(p.fee_sats)
        });
        let total_sats = spendable_sats
            .saturating_add(frozen_sats)
            .saturating_add(cashtokens_sats);

        BchBalanceSummary {
            confirmed_spendable_sats: confirmed_spendable,
            unconfirmed_spendable_sats: unconfirmed_spendable,
            spendable_sats,
            frozen_sats,
            cashtokens_quarantined_sats: cashtokens_sats,
            cashtokens_utxo_count: cashtokens_count,
            pending_outgoing_sats,
            total_sats,
            utxo_count: spendable_count,
            needs_consolidation_hint: spendable_count > UTXO_CONSOLIDATION_HINT_THRESHOLD,
        }
    }
}

/// High-level cross-platform Bitcoin Cash wallet engine.
pub struct BchWalletEngine<S: BchStorage, C: BchClock> {
    master_seed: Zeroizing<[u8; 64]>,
    storage_key: String,
    storage: Arc<S>,
    clock: Arc<C>,
    state: BchWalletState,
}

impl<S: BchStorage, C: BchClock> BchWalletEngine<S, C> {
    /// Load encrypted wallet state from `storage` (or initialize a fresh BIP-44 `m/44'/145'/0'`
    /// wallet state) completely offline before opening any Fulcrum connection.
    pub async fn load_or_create(
        mnemonic_phrase: &str,
        network: BchNetwork,
        storage_key: impl Into<String>,
        storage: Arc<S>,
        clock: Arc<C>,
    ) -> BchResult<Self> {
        let master_seed = mnemonic_to_seed(mnemonic_phrase)?;
        let storage_key = storage_key.into();
        let mut state = match storage.load_blob(&storage_key).await? {
            Some(blob) => {
                let loaded: BchWalletState = open_json(&master_seed, BCH_STORAGE_DOMAIN, &blob)?;
                if loaded.network != network {
                    return Err(BchError::InvalidArgument(
                        "persisted BCH state network mismatch".into(),
                    ));
                }
                loaded
            }
            None => BchWalletState::new(network, CURATED_FULCRUM_MAINNET_SERVERS[0]),
        };

        ensure_gap_addresses(&master_seed, &mut state)?;
        let engine = Self {
            master_seed,
            storage_key,
            storage,
            clock,
            state,
        };
        engine.persist().await?;
        Ok(engine)
    }

    /// Seal and persist the encrypted `NBB1` wallet state blob.
    pub async fn persist(&self) -> BchResult<()> {
        let blob = seal_json(&self.master_seed, BCH_STORAGE_DOMAIN, &self.state)?;
        self.storage.save_blob(&self.storage_key, &blob).await
    }

    pub fn state(&self) -> &BchWalletState {
        &self.state
    }

    pub fn projected_snapshot(&self) -> BchProjectedSnapshot {
        let state = &self.state;
        BchProjectedSnapshot {
            balance: state.balance_summary(),
            server_url: state.server_url.clone(),
            chain_tip: state.chain_tip,
            fee_rate_sat_per_byte: state.fee_rate_sat_per_byte,
            last_sync_secs: state.last_sync_secs,
            current_receive_address: self.current_receive_address().ok().map(|a| a.cashaddr),
            published_tip_address: self.published_tip_address().ok().map(|a| a.cashaddr),
            all_external_addresses: self.all_external_cashaddrs(),
            xpub: self.account_xpub().ok(),
            utxos: state.utxos.clone(),
            frozen_outpoints: state.frozen_outpoints.iter().cloned().collect(),
            pending_spent_outpoints: state.pending_spent_outpoints.iter().cloned().collect(),
            utxo_labels: state.utxo_labels.clone(),
            history: state.history.clone(),
            pending_outgoing: state.pending_outgoing.values().cloned().collect(),
            dsproofs: state.dsproofs.clone(),
            stranded_receipts: state.stranded_receipts.clone(),
        }
    }

    pub fn balance_summary(&self) -> BchBalanceSummary {
        self.state.balance_summary()
    }

    pub fn account_xpub(&self) -> BchResult<String> {
        derive_account_xpub(
            &self.master_seed,
            self.state.network,
            BchDerivationScheme::StandardBip44Coin145,
        )
    }

    pub fn current_receive_address(&self) -> BchResult<DerivedBchAddress> {
        find_or_derive(
            &self.master_seed,
            &self.state,
            BchChain::External,
            self.state.next_receive_index,
        )
    }

    pub fn published_tip_address(&self) -> BchResult<DerivedBchAddress> {
        find_or_derive(
            &self.master_seed,
            &self.state,
            BchChain::External,
            self.state.published_tip_index,
        )
    }

    /// Advance to the next fresh unused receive address and persist.
    pub async fn next_fresh_receive_address(&mut self) -> BchResult<DerivedBchAddress> {
        self.state.next_receive_index = self.state.next_receive_index.saturating_add(1);
        ensure_gap_addresses(&self.master_seed, &mut self.state)?;
        let addr = self.current_receive_address()?;
        self.persist().await?;
        Ok(addr)
    }

    /// Rotate the dedicated published Nostr tip address to the next unused external index.
    pub async fn rotate_published_tip_address(&mut self) -> BchResult<DerivedBchAddress> {
        let next = self
            .state
            .next_receive_index
            .max(self.state.published_tip_index.saturating_add(1));
        self.state.published_tip_index = next;
        if self.state.next_receive_index <= next {
            self.state.next_receive_index = next.saturating_add(1);
        }
        ensure_gap_addresses(&self.master_seed, &mut self.state)?;
        let addr = self.published_tip_address()?;
        self.persist().await?;
        Ok(addr)
    }

    /// Return priority-ordered watched Electrum scripthashes for `blockchain.scripthash.subscribe`:
    /// 1. Published Nostr tip address (`published_tip_index`)
    /// 2. Addresses currently holding live UTXOs
    /// 3. Active receive & change frontiers (`next_receive_index..` and `next_change_index..`)
    /// 4. Recent historical addresses (descending index)
    ///
    /// Ordering ensures the 100-scripthash Fulcrum subscription cap NEVER evicts the user's
    /// public tip address or active frontiers.
    pub fn watched_scripthashes(&self) -> Vec<String> {
        let mut ordered = Vec::with_capacity(self.state.derived_addresses.len());
        let mut seen = HashSet::with_capacity(self.state.derived_addresses.len());
        let mut push_unique = |sh: &str| {
            let norm = sh.to_ascii_lowercase();
            if seen.insert(norm.clone()) {
                ordered.push(norm);
            }
        };

        // 1. Dedicated published Nostr tip address first.
        if let Some(tip) = self
            .state
            .derived_addresses
            .iter()
            .find(|a| a.chain == BchChain::External && a.index == self.state.published_tip_index)
        {
            push_unique(&tip.scripthash);
        }
        // 2. Current receive address & all addresses currently holding UTXOs.
        if let Some(cur) = self
            .state
            .derived_addresses
            .iter()
            .find(|a| a.chain == BchChain::External && a.index == self.state.next_receive_index)
        {
            push_unique(&cur.scripthash);
        }
        for u in &self.state.utxos {
            push_unique(&u.scripthash);
        }
        // 3. Active External & Change frontiers (upcoming unused gap window).
        for a in self.state.derived_addresses.iter().filter(|a| match a.chain {
            BchChain::External => a.index >= self.state.next_receive_index,
            BchChain::Change => a.index >= self.state.next_change_index,
        }) {
            push_unique(&a.scripthash);
        }
        // 4. Remaining historical addresses, newest index first.
        let mut historical: Vec<&DerivedBchAddress> =
            self.state.derived_addresses.iter().collect();
        historical.sort_by(|a, b| b.index.cmp(&a.index).then_with(|| a.chain.cmp(&b.chain)));
        for a in historical {
            push_unique(&a.scripthash);
        }
        ordered
    }

    /// Return all derived External CashAddrs (starting with `published_tip_address` and
    /// `current_receive_address`), enabling tip and merchant order verification across
    /// rotated addresses.
    pub fn all_external_cashaddrs(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut push = |addr: String| {
            let lower = addr.to_ascii_lowercase();
            if seen.insert(lower) {
                out.push(addr);
            }
        };
        if let Ok(tip) = self.published_tip_address() {
            push(tip.cashaddr);
        }
        if let Ok(cur) = self.current_receive_address() {
            push(cur.cashaddr);
        }
        for a in self
            .state
            .derived_addresses
            .iter()
            .filter(|a| a.chain == BchChain::External)
        {
            push(a.cashaddr.clone());
        }
        out
    }

    pub async fn set_utxo_frozen(&mut self, outpoint: &str, frozen: bool) -> BchResult<()> {
        let key = outpoint.trim().to_ascii_lowercase();
        if frozen {
            self.state.frozen_outpoints.insert(key);
        } else {
            self.state.frozen_outpoints.remove(&key);
        }
        self.persist().await
    }

    pub async fn set_utxo_label(&mut self, outpoint: &str, label: Option<String>) -> BchResult<()> {
        let key = outpoint.trim().to_ascii_lowercase();
        match label.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            Some(l) => {
                self.state.utxo_labels.insert(key, l);
            }
            None => {
                self.state.utxo_labels.remove(&key);
            }
        }
        self.persist().await
    }

    pub async fn set_tx_memo(&mut self, txid: &str, memo: Option<String>) -> BchResult<()> {
        let key = txid.trim().to_ascii_lowercase();
        match memo.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            Some(m) => {
                self.state.tx_memos.insert(key.clone(), m);
            }
            None => {
                self.state.tx_memos.remove(&key);
            }
        }
        for h in &mut self.state.history {
            if h.txid == key {
                h.memo = self.state.tx_memos.get(&key).cloned();
            }
        }
        self.persist().await
    }

    pub async fn record_stranded_receipt(&mut self, receipt: StrandedTipReceipt) -> BchResult<()> {
        if !self.state.stranded_receipts.iter().any(|r| r.txid == receipt.txid) {
            self.state.stranded_receipts.push(receipt);
            self.persist().await?;
        }
        Ok(())
    }

    pub async fn clear_stranded_receipt(&mut self, txid: &str) -> BchResult<()> {
        let norm = txid.trim().to_ascii_lowercase();
        self.state.stranded_receipts.retain(|r| r.txid != norm);
        self.persist().await
    }

    /// Estimate exact multi-input fee for sending `amount_sats` to `recipient_cashaddr`.
    pub fn estimate_fee(
        &self,
        recipient_cashaddr: &str,
        amount_sats: u64,
        op_return_data: Option<&[u8]>,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchFeeEstimate> {
        let decoded =
            parse_cashaddr_with_default_network(recipient_cashaddr, self.state.network.cashaddr_network())
                .map_err(|e| BchError::InvalidAddress(e.to_string()))?;
        let mut out_lens = vec![decoded.script_pubkey().len()];
        if let Some(op) = op_return_data {
            out_lens.push(encode_op_return_script(op)?.len());
        }
        let rate = fee_rate_override
            .unwrap_or(self.state.fee_rate_sat_per_byte)
            .clamp(DEFAULT_MIN_FEE_PER_BYTE, MAX_SAFE_FEE_PER_BYTE);
        let sel = select_coins(
            &self.state.utxos,
            &self.state.frozen_outpoints,
            &self.state.pending_spent_outpoints,
            self.state.chain_tip,
            amount_sats,
            &out_lens,
            rate,
        )?;
        Ok(BchFeeEstimate {
            fee_sats: sel.fee_sats,
            fee_rate_per_byte: rate,
            estimated_bytes: sel.estimated_bytes,
            input_count: sel.selected.len(),
            change_sats: sel.change_sats,
            sendable_amount_sats: sel.send_amount_sats,
        })
    }

    /// Estimate exact multi-input `Send Max` sweeping all spendable non-token UTXOs.
    pub fn estimate_send_max(
        &self,
        recipient_cashaddr: &str,
        op_return_data: Option<&[u8]>,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchFeeEstimate> {
        let decoded =
            parse_cashaddr_with_default_network(recipient_cashaddr, self.state.network.cashaddr_network())
                .map_err(|e| BchError::InvalidAddress(e.to_string()))?;
        let mut out_lens = vec![decoded.script_pubkey().len()];
        if let Some(op) = op_return_data {
            out_lens.push(encode_op_return_script(op)?.len());
        }
        let rate = fee_rate_override
            .unwrap_or(self.state.fee_rate_sat_per_byte)
            .clamp(DEFAULT_MIN_FEE_PER_BYTE, MAX_SAFE_FEE_PER_BYTE);
        let sel = select_coins_send_max(
            &self.state.utxos,
            &self.state.frozen_outpoints,
            &self.state.pending_spent_outpoints,
            self.state.chain_tip,
            &out_lens,
            rate,
        )?;
        Ok(BchFeeEstimate {
            fee_sats: sel.fee_sats,
            fee_rate_per_byte: rate,
            estimated_bytes: sel.estimated_bytes,
            input_count: sel.selected.len(),
            change_sats: 0,
            sendable_amount_sats: sel.send_amount_sats,
        })
    }

    /// Atomic Fulcrum sync: commits new UTXO/history state ONLY if every Fulcrum batch succeeds.
    /// Transient errors leave cached encrypted balances intact.
    pub async fn sync<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
    ) -> BchResult<BchBalanceSummary> {
        let client = FulcrumClient::new(transport);
        let handshake = client.ensure_handshake(self.state.network).await?;
        let relay_fee = client
            .get_relay_fee_sat_per_byte()
            .await
            .unwrap_or(DEFAULT_MIN_FEE_PER_BYTE);
        let supports_v15_tokens = handshake.protocol_version >= (1, 5);

        // Work on a cloned staging copy so partial network failure NEVER clobbers state!
        let mut next = self.state.clone();
        next.server_url = transport.server_url().to_string();
        let now_secs = self.clock.now_secs();
        next.chain_tip = sanitize_chain_tip(
            handshake.tip_height,
            next.chain_tip,
            now_secs,
            self.state.network,
        );
        next.fee_rate_sat_per_byte = relay_fee;
        ensure_gap_addresses(&self.master_seed, &mut next)?;

        let scripthashes: Vec<String> = next
            .derived_addresses
            .iter()
            .map(|a| a.scripthash.clone())
            .collect();
        // Query history BEFORE listunspent so a tx indexed between the two calls is already
        // reflected in `unspent_batches` (and below we also verify `seen_outpoints` consistency
        // directly to guard against out-of-order/sharded Fulcrum snapshots).
        let history_batches = client.batch_get_history(&scripthashes).await?;
        let unspent_batches = client.batch_list_unspent(&scripthashes).await?;

        let mut new_utxos: Vec<SpendableUtxo> = Vec::new();
        let mut seen_outpoints: HashSet<String> = HashSet::new();
        let mut tx_heights: BTreeMap<String, i64> = BTreeMap::new();
        let mut tx_fees: BTreeMap<String, u64> = BTreeMap::new();
        let mut max_used_ext: Option<u32> = None;
        let mut max_used_chg: Option<u32> = None;

        for ((addr, utxo_rows), hist_rows) in next
            .derived_addresses
            .iter()
            .zip(unspent_batches)
            .zip(history_batches)
        {
            if !hist_rows.is_empty() || !utxo_rows.is_empty() {
                match addr.chain {
                    BchChain::External => {
                        max_used_ext = Some(max_used_ext.map_or(addr.index, |m| m.max(addr.index)));
                    }
                    BchChain::Change => {
                        max_used_chg = Some(max_used_chg.map_or(addr.index, |m| m.max(addr.index)));
                    }
                }
            }

            for hrow in hist_rows {
                tx_heights
                    .entry(hrow.txid.clone())
                    .and_modify(|h| {
                        if hrow.height > *h {
                            *h = hrow.height;
                        }
                    })
                    .or_insert(hrow.height);
                if let Some(f) = hrow.fee_sats {
                    tx_fees.insert(hrow.txid, f);
                }
            }

            for urow in utxo_rows {
                let key = outpoint_key(&urow.txid, urow.vout);
                if !seen_outpoints.insert(key) {
                    continue;
                }
                new_utxos.push(SpendableUtxo {
                    txid: urow.txid,
                    vout: urow.vout,
                    value_sats: urow.value_sats,
                    height: urow.height,
                    is_coinbase: false,
                    has_cashtokens: urow.has_token_data,
                    chain: addr.chain,
                    hd_index: addr.index,
                    cashaddr: addr.cashaddr.clone(),
                    script_pubkey_hex: addr.script_pubkey_hex.clone(),
                    scripthash: addr.scripthash.clone(),
                    synthetic_local: false,
                });
            }
        }

        // Advance next_receive_index & next_change_index monotonically past all used indices.
        if let Some(m) = max_used_ext {
            next.next_receive_index = next.next_receive_index.max(m.saturating_add(1));
        }
        if let Some(m) = max_used_chg {
            next.next_change_index = next.next_change_index.max(m.saturating_add(1));
        }
        ensure_gap_addresses(&self.master_seed, &mut next)?;

        // Fetch missing raw transactions ordered strictly by RECENCY (unconfirmed first, then
        // highest block height descending — never lexicographical txid order!), PLUS all uncached
        // UTXO funding txs for defense-in-depth CashTokens 0xef & coinbase checks.
        let mut needed_txids: Vec<String> = Vec::new();
        let mut needed_set: HashSet<String> = HashSet::new();
        for u in &new_utxos {
            if !next.tx_cache.contains_key(&u.txid)
                && (!supports_v15_tokens || !u.has_cashtokens)
                && needed_set.insert(u.txid.clone())
            {
                needed_txids.push(u.txid.clone());
            }
        }
        let mut recent_txs: Vec<(&String, i64)> = tx_heights.iter().map(|(k, &v)| (k, v)).collect();
        recent_txs.sort_by(|(a_id, a_h), (b_id, b_h)| {
            let a_unconf = *a_h <= 0;
            let b_unconf = *b_h <= 0;
            b_unconf
                .cmp(&a_unconf)
                .then_with(|| b_h.cmp(a_h))
                .then_with(|| a_id.cmp(b_id))
        });
        for (txid, _) in recent_txs.iter().take(100) {
            if !next.tx_cache.contains_key(*txid) && needed_set.insert((*txid).clone()) {
                needed_txids.push((*txid).clone());
            }
        }
        for txid in needed_txids {
            if let Ok(parsed) = client.get_raw_transaction(&txid).await {
                next.tx_cache.insert(txid, parsed);
            }
        }

        // Also fetch missing parent input txs for the 50 newest transactions so outgoing
        // `compute_tx_net_delta` knows spent input values even on fresh/restored wallets.
        let mut parent_needed: Vec<String> = Vec::new();
        let mut parent_seen: HashSet<String> = HashSet::new();
        for (txid, _) in recent_txs.iter().take(50) {
            if let Some(parsed) = next.tx_cache.get(*txid) {
                for inp in &parsed.inputs {
                    if inp.prev_txid != "00".repeat(32)
                        && !next.tx_cache.contains_key(&inp.prev_txid)
                        && parent_seen.insert(inp.prev_txid.clone())
                    {
                        parent_needed.push(inp.prev_txid.clone());
                        if parent_needed.len() >= 50 {
                            break;
                        }
                    }
                }
            }
            if parent_needed.len() >= 50 {
                break;
            }
        }
        for prev_txid in parent_needed {
            if let Ok(parsed) = client.get_raw_transaction(&prev_txid).await {
                next.tx_cache.insert(prev_txid, parsed);
            }
        }

        // Defense-in-depth CashTokens 0xef check & coinbase detection from parsed raw txs!
        // FAIL CLOSED: on Fulcrum < 1.5 (where `listunspent` lacks `token_data`), any UTXO whose
        // raw funding tx could not be fetched MUST be quarantined to prevent token burn.
        for u in &mut new_utxos {
            if let Some(parsed) = next.tx_cache.get(&u.txid) {
                if let Some(out) = parsed.outputs.iter().find(|o| o.vout == u.vout)
                    && out.has_cashtokens
                {
                    u.has_cashtokens = true;
                }
                if is_coinbase_tx(parsed) {
                    u.is_coinbase = true;
                }
            } else if !supports_v15_tokens && !u.has_cashtokens {
                u.has_cashtokens = true;
            }
        }

        // Reconcile pending outgoing broadcasts (including WAL BroadcastPending / Ambiguous)
        // and synthetic 0-conf change UTXOs.
        //
        // TOCTOU defense: compute to a fixed point which pending transactions are NOT yet
        // reflected in `seen_outpoints` (e.g. a spent input is still present in `listunspent`,
        // or a chained child tx spent synthetic change from an unreflected parent tx). Even if
        // `batch_get_history` already reports `txid` in mempool or confirmed (`h > 0`), we MUST
        // preserve spend locks and synthetic change until `listunspent` actually catches up!
        let mut unreflected_in_unspent: HashSet<String> = HashSet::new();
        let mut virtual_unspent: HashSet<String> = seen_outpoints.clone();
        for (txid, pend) in &next.pending_outgoing {
            let indexed = tx_heights.contains_key(txid);
            let stale_input = pend
                .spent_outpoints
                .iter()
                .any(|op| virtual_unspent.contains(op));
            if !indexed || stale_input {
                unreflected_in_unspent.insert(txid.clone());
                if let Some(ref synth) = pend.synthetic_change {
                    virtual_unspent.insert(synth.outpoint_key());
                }
            }
        }
        loop {
            let mut added = false;
            for (txid, pend) in &next.pending_outgoing {
                if unreflected_in_unspent.contains(txid) {
                    continue;
                }
                if pend
                    .spent_outpoints
                    .iter()
                    .any(|op| virtual_unspent.contains(op))
                {
                    unreflected_in_unspent.insert(txid.clone());
                    if let Some(ref synth) = pend.synthetic_change {
                        virtual_unspent.insert(synth.outpoint_key());
                    }
                    added = true;
                }
            }
            if !added {
                break;
            }
        }

        let mut still_pending: BTreeMap<String, PendingBroadcastBchTx> = BTreeMap::new();
        let mut new_pending_spent: BTreeSet<String> = BTreeSet::new();
        for (txid, mut pend) in next.pending_outgoing.into_iter() {
            let indexed_height = tx_heights.get(&txid).copied();
            let utxo_snapshot_stale = unreflected_in_unspent.contains(&txid);
            if let Some(h) = indexed_height {
                if utxo_snapshot_stale {
                    // History already sees `txid`, but `listunspent` still contains spent inputs
                    // (or predates a parent synthetic change input): keep spend locks & synthetic
                    // change intact until a subsequent sync returns a consistent UTXO set!
                    pend.status = PendingTxStatus::BroadcastAccepted;
                    pend.missing_sync_count = 0;
                    for op in &pend.spent_outpoints {
                        new_pending_spent.insert(op.clone());
                    }
                    if let Some(ref synth) = pend.synthetic_change
                        && seen_outpoints.insert(synth.outpoint_key())
                    {
                        new_utxos.push(synth.clone());
                    }
                    still_pending.insert(txid, pend);
                    continue;
                }
                if h > 0 {
                    // Confirmed on-chain AND reflected consistently in `listunspent`: fully reconciled!
                    continue;
                }
                // Indexed in mempool AND reflected consistently in `listunspent`.
                pend.status = PendingTxStatus::BroadcastAccepted;
                pend.missing_sync_count = 0;
                still_pending.insert(txid, pend);
            } else if pend.status != PendingTxStatus::BroadcastAccepted {
                // Ambiguous or interrupted WAL broadcast: probe Fulcrum directly before deciding!
                if let Ok(parsed) = client.get_raw_transaction(&txid).await {
                    next.tx_cache.insert(txid.clone(), parsed);
                    pend.status = PendingTxStatus::BroadcastAccepted;
                    pend.missing_sync_count = 0;
                    for op in &pend.spent_outpoints {
                        new_pending_spent.insert(op.clone());
                    }
                    if let Some(ref synth) = pend.synthetic_change
                        && seen_outpoints.insert(synth.outpoint_key())
                    {
                        new_utxos.push(synth.clone());
                    }
                } else {
                    // Still uncertain: NEVER auto-release spend locks on an ambiguous tx!
                    pend.status = PendingTxStatus::Ambiguous;
                    for op in &pend.spent_outpoints {
                        new_pending_spent.insert(op.clone());
                    }
                }
                still_pending.insert(txid, pend);
            } else if pend.missing_sync_count < MAX_SYNTHETIC_MISSING_SYNCS {
                // Accepted broadcast not yet visible in Fulcrum index: preserve write-ahead spend locks & synthetic change!
                pend.missing_sync_count += 1;
                for op in &pend.spent_outpoints {
                    new_pending_spent.insert(op.clone());
                }
                if let Some(ref synth) = pend.synthetic_change
                    && seen_outpoints.insert(synth.outpoint_key())
                {
                    new_utxos.push(synth.clone());
                }
                still_pending.insert(txid, pend);
            } else {
                // Never silently drop BroadcastAccepted spend locks after N lagging syncs:
                // probe Fulcrum directly — keep locked as Ambiguous unless definitively absent.
                match client.get_raw_transaction(&txid).await {
                    Ok(parsed) => {
                        next.tx_cache.insert(txid.clone(), parsed);
                        pend.missing_sync_count = 0;
                        for op in &pend.spent_outpoints {
                            new_pending_spent.insert(op.clone());
                        }
                        if let Some(ref synth) = pend.synthetic_change
                            && seen_outpoints.insert(synth.outpoint_key())
                        {
                            new_utxos.push(synth.clone());
                        }
                        still_pending.insert(txid, pend);
                    }
                    Err(BchError::Electrum { ref message, .. })
                        if is_tx_not_found_message(message) =>
                    {
                        // Server definitively confirms tx is no longer in mempool/chain.
                    }
                    Err(_) => {
                        pend.status = PendingTxStatus::Ambiguous;
                        for op in &pend.spent_outpoints {
                            new_pending_spent.insert(op.clone());
                        }
                        still_pending.insert(txid, pend);
                    }
                }
            }
        }
        next.pending_outgoing = still_pending;
        next.pending_spent_outpoints = new_pending_spent;

        // Preserve synthetic sweep outputs until Fulcrum's `listunspent` actually indexes them
        // (or a cached spending tx consumes them), avoiding TOCTOU balance flicker when
        // `get_history` sees `sweep_txid` before `listunspent` catches up.
        let mut still_sweeps: BTreeMap<String, (SpendableUtxo, u32)> = BTreeMap::new();
        for (sweep_txid, (utxo, miss_count)) in next.pending_sweeps.into_iter() {
            let op_key = utxo.outpoint_key();
            if seen_outpoints.contains(&op_key) {
                continue;
            }
            let spent_by_cached = next.tx_cache.values().any(|tx| {
                tx.inputs
                    .iter()
                    .any(|inp| inp.prev_txid == utxo.txid && inp.prev_vout == utxo.vout)
            });
            if spent_by_cached {
                continue;
            }
            if miss_count < MAX_SYNTHETIC_MISSING_SYNCS {
                seen_outpoints.insert(op_key);
                new_utxos.push(utxo.clone());
                still_sweeps.insert(sweep_txid, (utxo, miss_count + 1));
            }
        }
        next.pending_sweeps = still_sweeps;
        next.utxos = new_utxos;

        // Fetch missing block headers for confirmed timestamps (bounded to 40 per sync).
        let mut needed_heights: BTreeSet<u64> = BTreeSet::new();
        for &h in tx_heights.values() {
            if h > 0 {
                let hu = h as u64;
                if !next.block_headers.contains_key(&hu) {
                    needed_heights.insert(hu);
                }
            }
        }
        for h in needed_heights.into_iter().rev().take(40) {
            if let Ok(hdr) = client.get_block_header(h).await {
                next.block_headers.insert(h, hdr);
            }
        }

        // Check 0-conf DSProofs on unconfirmed transactions affecting our wallet.
        let mut active_dsproofs = Vec::new();
        for (txid, &h) in &tx_heights {
            if h <= 0
                && let Ok(Some(proof)) = client.get_dsproof(txid).await
            {
                active_dsproofs.push(proof);
            }
        }
        next.dsproofs = active_dsproofs;

        // Enforce bounded recency-preserving caps on caches so encrypted NBB1 stays compact
        // without ever evicting live UTXO funding txs or parent inputs of recent history entries.
        if next.tx_cache.len() > MAX_TX_CACHE_ENTRIES {
            let mut pinned: HashSet<String> = next.utxos.iter().map(|u| u.txid.clone()).collect();
            for (txid, _) in recent_txs.iter().take(100) {
                pinned.insert((*txid).clone());
                if let Some(parsed) = next.tx_cache.get(*txid) {
                    for inp in &parsed.inputs {
                        pinned.insert(inp.prev_txid.clone());
                    }
                }
            }
            let mut evictable: Vec<(String, i64)> = next
                .tx_cache
                .keys()
                .filter(|k| !pinned.contains(*k))
                .map(|k| {
                    let h = tx_heights.get(k).copied().unwrap_or(1);
                    let sort_h = if h <= 0 { i64::MAX } else { h };
                    (k.clone(), sort_h)
                })
                .collect();
            // Evict oldest confirmed height first (lowest `sort_h`).
            evictable.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
            let excess = next.tx_cache.len().saturating_sub(MAX_TX_CACHE_ENTRIES);
            for (k, _) in evictable.into_iter().take(excess) {
                next.tx_cache.remove(&k);
            }
        }
        while next.block_headers.len() > MAX_HEADER_CACHE_ENTRIES {
            if let Some(first_h) = next.block_headers.keys().next().copied() {
                next.block_headers.remove(&first_h);
            }
        }

        // Build newest-first deduplicated transaction history with exact integer net deltas.
        let own_scripts: HashSet<&str> = next
            .derived_addresses
            .iter()
            .map(|a| a.script_pubkey_hex.as_str())
            .collect();
        let mut history: Vec<BchHistoryEntry> = Vec::with_capacity(tx_heights.len());
        for (txid, raw_h) in &tx_heights {
            let confirmed = *raw_h > 0;
            let height = if confirmed { Some(*raw_h as u64) } else { None };
            let timestamp = height
                .and_then(|h| next.block_headers.get(&h))
                .map(|hdr| hdr.timestamp);
            let (net_delta_sats, computed_fee) =
                compute_tx_net_delta(txid, &next.tx_cache, &own_scripts);
            let fee_sats = tx_fees.get(txid).copied().or(computed_fee);
            let memo = next.tx_memos.get(txid).cloned();
            history.push(BchHistoryEntry {
                txid: txid.clone(),
                height,
                timestamp,
                net_delta_sats,
                fee_sats,
                confirmed,
                memo,
            });
        }
        // Sort newest-first: unconfirmed first, then descending block height, then txid.
        history.sort_by(|a, b| {
            a.confirmed
                .cmp(&b.confirmed)
                .then_with(|| b.height.unwrap_or(u64::MAX).cmp(&a.height.unwrap_or(u64::MAX)))
                .then_with(|| b.timestamp.unwrap_or(0).cmp(&a.timestamp.unwrap_or(0)))
                .then_with(|| a.txid.cmp(&b.txid))
        });
        next.history = history;
        next.last_sync_secs = self.clock.now_secs();

        // Atomic commit & encrypted persist!
        self.state = next;
        self.persist().await?;
        Ok(self.balance_summary())
    }

    /// Full BIP-44 gap-limit (`20`) discovery rescan across External (`0`) and Change (`1`) chains.
    pub async fn full_rescan<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
    ) -> BchResult<BchBalanceSummary> {
        let client = FulcrumClient::new(transport);
        client.ensure_handshake(self.state.network).await?;

        for chain in [BchChain::External, BchChain::Change] {
            let mut cursor: u32 = 0;
            let mut last_used: Option<u32> = None;
            loop {
                let mut batch_addrs = Vec::with_capacity(HD_GAP_LIMIT as usize);
                for offset in 0..HD_GAP_LIMIT {
                    batch_addrs.push(derive_bch_address(
                        &self.master_seed,
                        self.state.network,
                        BchDerivationScheme::StandardBip44Coin145,
                        chain,
                        cursor + offset,
                    )?);
                }
                let shs: Vec<String> = batch_addrs.iter().map(|a| a.scripthash.clone()).collect();
                let hists = client.batch_get_history(&shs).await?;
                let mut found_any_in_window = false;
                for (addr, hist) in batch_addrs.iter().zip(hists.iter()) {
                    if !hist.is_empty() {
                        found_any_in_window = true;
                        last_used = Some(addr.index);
                    }
                }
                cursor += HD_GAP_LIMIT;
                if !found_any_in_window || cursor >= 2_000 {
                    break;
                }
            }
            if let Some(idx) = last_used {
                match chain {
                    BchChain::External => {
                        self.state.next_receive_index =
                            self.state.next_receive_index.max(idx.saturating_add(1));
                    }
                    BchChain::Change => {
                        self.state.next_change_index =
                            self.state.next_change_index.max(idx.saturating_add(1));
                    }
                }
            }
        }
        ensure_gap_addresses(&self.master_seed, &mut self.state)?;
        self.sync(transport).await
    }

    /// Send exact `amount_sats` to `recipient_cashaddr` with optional 24-byte `OP_RETURN`,
    /// write-ahead spend locks, synthetic 0-conf change materialization, and 1x pre-mempool
    /// conflict retry (never auto-retrying `BroadcastAmbiguous`).
    pub async fn send<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        recipient_cashaddr: &str,
        amount_sats: u64,
        op_return_data: Option<&[u8]>,
        local_memo: Option<String>,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchSendResult> {
        let mut attempt = 0u8;
        loop {
            match self
                .send_once(
                    transport,
                    recipient_cashaddr,
                    amount_sats,
                    op_return_data,
                    local_memo.clone(),
                    fee_rate_override,
                    false,
                )
                .await
            {
                Ok(res) => return Ok(res),
                Err(e) if attempt == 0 && e.is_retryable_mempool_conflict() => {
                    attempt += 1;
                    self.sync(transport).await?;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Sweep all spendable non-token UTXOs (`Send Max`) to `recipient_cashaddr`.
    pub async fn send_max<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        recipient_cashaddr: &str,
        op_return_data: Option<&[u8]>,
        local_memo: Option<String>,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchSendResult> {
        let mut attempt = 0u8;
        loop {
            match self
                .send_once(
                    transport,
                    recipient_cashaddr,
                    0,
                    op_return_data,
                    local_memo.clone(),
                    fee_rate_override,
                    true,
                )
                .await
            {
                Ok(res) => return Ok(res),
                Err(e) if attempt == 0 && e.is_retryable_mempool_conflict() => {
                    attempt += 1;
                    self.sync(transport).await?;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Consolidate up to 100 smallest spendable UTXOs into a single clean HD change output.
    pub async fn consolidate_utxos<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchSendResult> {
        let rate = fee_rate_override
            .unwrap_or(self.state.fee_rate_sat_per_byte)
            .clamp(DEFAULT_MIN_FEE_PER_BYTE, MAX_SAFE_FEE_PER_BYTE);
        let sel = select_coins_for_consolidation(
            &self.state.utxos,
            &self.state.frozen_outpoints,
            &self.state.pending_spent_outpoints,
            self.state.chain_tip,
            rate,
        )?;
        let change_idx = self.state.next_change_index;
        let dest = derive_bch_address(
            &self.master_seed,
            self.state.network,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::Change,
            change_idx,
        )?;
        let dest_addr = dest.cashaddr.clone();
        let dest_script = hex::decode(&dest.script_pubkey_hex).expect("valid hex");
        let send_amount = sel.send_amount_sats;
        self.execute_selected_tx(
            transport,
            sel,
            vec![(dest_addr, dest_script, send_amount)],
            None,
            Some(dest),
            Some("UTXO consolidation".into()),
            true,
        )
        .await
    }

    /// Send to multiple BCH recipients in a single transaction (useful for tip splits and
    /// multi-merchant checkout) with full WAL safety, change materialization, and 1x conflict retry.
    pub async fn send_many<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        recipients: &[BchOutputRecipient],
        op_return_data: Option<&[u8]>,
        local_memo: Option<String>,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchSendResult> {
        if recipients.is_empty() {
            return Err(BchError::InvalidArgument(
                "send_many requires at least one recipient".into(),
            ));
        }
        let mut attempt = 0u8;
        loop {
            match self
                .send_many_once(
                    transport,
                    recipients,
                    op_return_data,
                    local_memo.clone(),
                    fee_rate_override,
                )
                .await
            {
                Ok(res) => return Ok(res),
                Err(e) if attempt == 0 && e.is_retryable_mempool_conflict() => {
                    attempt += 1;
                    self.sync(transport).await?;
                }
                Err(e) => return Err(e),
            }
        }
    }

    async fn send_many_once<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        recipients: &[BchOutputRecipient],
        op_return_data: Option<&[u8]>,
        local_memo: Option<String>,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchSendResult> {
        let mut decoded_outputs: Vec<(String, Vec<u8>, u64)> =
            Vec::with_capacity(recipients.len());
        let mut out_lens: Vec<usize> = Vec::with_capacity(recipients.len() + 1);
        let mut total_target: u64 = 0;

        for r in recipients {
            if r.amount_sats < BCH_DUST_FLOOR_SATS {
                return Err(BchError::DustOutput {
                    amount: r.amount_sats,
                    dust_floor: BCH_DUST_FLOOR_SATS,
                });
            }
            let dec = parse_cashaddr_with_default_network(
                &r.cashaddr,
                self.state.network.cashaddr_network(),
            )
            .map_err(|e| BchError::InvalidAddress(e.to_string()))?;
            let script = dec.script_pubkey();
            out_lens.push(script.len());
            decoded_outputs.push((dec.encode(), script, r.amount_sats));
            total_target = total_target
                .checked_add(r.amount_sats)
                .ok_or_else(|| BchError::InvalidArgument("recipient sum overflow".into()))?;
        }

        let op_script = match op_return_data {
            Some(data) => Some(encode_op_return_script(data)?),
            None => None,
        };
        if let Some(ref os) = op_script {
            out_lens.push(os.len());
        }

        let rate = fee_rate_override
            .unwrap_or(self.state.fee_rate_sat_per_byte)
            .clamp(DEFAULT_MIN_FEE_PER_BYTE, MAX_SAFE_FEE_PER_BYTE);

        let sel = select_coins(
            &self.state.utxos,
            &self.state.frozen_outpoints,
            &self.state.pending_spent_outpoints,
            self.state.chain_tip,
            total_target,
            &out_lens,
            rate,
        )?;

        let change_dest = if sel.change_sats >= BCH_DUST_FLOOR_SATS {
            Some(derive_bch_address(
                &self.master_seed,
                self.state.network,
                BchDerivationScheme::StandardBip44Coin145,
                BchChain::Change,
                self.state.next_change_index,
            )?)
        } else {
            None
        };

        self.execute_selected_tx(
            transport,
            sel,
            decoded_outputs,
            op_script,
            change_dest,
            local_memo,
            false,
        )
        .await
    }

    /// Rebroadcast a stored WAL raw transaction (e.g. after an ambiguous timeout) safely without
    /// altering inputs or creating a double-spend.
    pub async fn rebroadcast_pending_tx<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        txid: &str,
    ) -> BchResult<String> {
        let norm = txid.trim().to_ascii_lowercase();
        let raw_hex = self
            .state
            .pending_outgoing
            .get(&norm)
            .and_then(|p| p.raw_tx_hex.clone())
            .ok_or_else(|| {
                BchError::InvalidArgument(format!(
                    "No stored raw transaction found for pending tx {norm}"
                ))
            })?;
        let client = FulcrumClient::new(transport);
        client.ensure_handshake(self.state.network).await?;
        let accepted_txid = client.broadcast_transaction(&raw_hex).await?;
        if let Some(pend) = self.state.pending_outgoing.get_mut(&norm) {
            pend.status = PendingTxStatus::BroadcastAccepted;
            pend.missing_sync_count = 0;
            if let Some(ref synth) = pend.synthetic_change
                && !self
                    .state
                    .utxos
                    .iter()
                    .any(|u| u.outpoint_key() == synth.outpoint_key())
            {
                self.state.utxos.push(synth.clone());
            }
        }
        self.persist().await?;
        Ok(accepted_txid)
    }

    /// Explicitly verify an ambiguous outgoing transaction is NOT in the mempool/chain before
    /// releasing its write-ahead spend locks.
    ///
    /// Returns `Ok(true)` if the tx was confirmed absent and locks were safely released, or
    /// `Ok(false)` if the tx WAS found on Fulcrum (transitioning it to `BroadcastAccepted` instead).
    pub async fn release_ambiguous_tx<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        txid: &str,
    ) -> BchResult<bool> {
        let norm = txid.trim().to_ascii_lowercase();
        let Some(pend) = self.state.pending_outgoing.get(&norm).cloned() else {
            return Ok(false);
        };
        let client = FulcrumClient::new(transport);
        client.ensure_handshake(self.state.network).await?;
        match client.get_raw_transaction(&norm).await {
            Ok(parsed) => {
                // Transaction actually propagated! Promote to BroadcastAccepted and refuse to double-spend.
                self.state.tx_cache.insert(norm.clone(), parsed);
                if let Some(entry) = self.state.pending_outgoing.get_mut(&norm) {
                    entry.status = PendingTxStatus::BroadcastAccepted;
                    entry.missing_sync_count = 0;
                    if let Some(ref synth) = entry.synthetic_change
                        && !self
                            .state
                            .utxos
                            .iter()
                            .any(|u| u.outpoint_key() == synth.outpoint_key())
                    {
                        self.state.utxos.push(synth.clone());
                    }
                }
                self.persist().await?;
                Ok(false)
            }
            Err(BchError::Electrum { ref message, .. }) if is_tx_not_found_message(message) => {
                // Server definitively reports tx unknown: safely release spend locks & synthetic UTXO.
                self.state.pending_outgoing.remove(&norm);
                for op in &pend.spent_outpoints {
                    self.state.pending_spent_outpoints.remove(op);
                }
                self.state
                    .utxos
                    .retain(|u| !(u.synthetic_local && u.txid == norm));
                self.persist().await?;
                Ok(true)
            }
            Err(other_err) => Err(other_err),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_once<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        recipient_cashaddr: &str,
        amount_sats: u64,
        op_return_data: Option<&[u8]>,
        local_memo: Option<String>,
        fee_rate_override: Option<u64>,
        is_send_max: bool,
    ) -> BchResult<BchSendResult> {
        let decoded =
            parse_cashaddr_with_default_network(recipient_cashaddr, self.state.network.cashaddr_network())
                .map_err(|e| BchError::InvalidAddress(e.to_string()))?;
        let canonical_recipient = decoded.encode();
        let recipient_script = decoded.script_pubkey();

        let op_script = match op_return_data {
            Some(data) => Some(encode_op_return_script(data)?),
            None => None,
        };
        let mut out_lens = vec![recipient_script.len()];
        if let Some(ref os) = op_script {
            out_lens.push(os.len());
        }

        let rate = fee_rate_override
            .unwrap_or(self.state.fee_rate_sat_per_byte)
            .clamp(DEFAULT_MIN_FEE_PER_BYTE, MAX_SAFE_FEE_PER_BYTE);

        let sel = if is_send_max {
            select_coins_send_max(
                &self.state.utxos,
                &self.state.frozen_outpoints,
                &self.state.pending_spent_outpoints,
                self.state.chain_tip,
                &out_lens,
                rate,
            )?
        } else {
            select_coins(
                &self.state.utxos,
                &self.state.frozen_outpoints,
                &self.state.pending_spent_outpoints,
                self.state.chain_tip,
                amount_sats,
                &out_lens,
                rate,
            )?
        };

        let change_dest = if sel.change_sats >= BCH_DUST_FLOOR_SATS {
            Some(derive_bch_address(
                &self.master_seed,
                self.state.network,
                BchDerivationScheme::StandardBip44Coin145,
                BchChain::Change,
                self.state.next_change_index,
            )?)
        } else {
            None
        };

        let send_amount = sel.send_amount_sats;
        self.execute_selected_tx(
            transport,
            sel,
            vec![(canonical_recipient, recipient_script, send_amount)],
            op_script,
            change_dest,
            local_memo,
            false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_selected_tx<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        sel: crate::coin_selection::CoinSelectionResult,
        recipient_outputs: Vec<(String, Vec<u8>, u64)>,
        op_return_script: Option<Vec<u8>>,
        change_dest: Option<DerivedBchAddress>,
        local_memo: Option<String>,
        is_self_consolidation: bool,
    ) -> BchResult<BchSendResult> {
        let mut signing_inputs = Vec::with_capacity(sel.selected.len());
        let mut spent_keys = Vec::with_capacity(sel.selected.len());
        for utxo in &sel.selected {
            let (sk, pk_bytes) = derive_bch_signing_key(
                &self.master_seed,
                self.state.network,
                BchDerivationScheme::StandardBip44Coin145,
                utxo.chain,
                utxo.hd_index,
            )?;
            let prev_script = hex::decode(&utxo.script_pubkey_hex)
                .map_err(|e| BchError::InvalidTx(format!("corrupt UTXO script hex: {e}")))?;
            signing_inputs.push(SigningInputSpec {
                prev_txid: utxo.txid.clone(),
                prev_vout: utxo.vout,
                value_sats: utxo.value_sats,
                prev_script_pubkey: prev_script,
                secret_key: Zeroizing::new(*sk),
                pubkey_bytes: pk_bytes,
            });
            spent_keys.push(utxo.outpoint_key());
        }

        let primary_recipient = recipient_outputs
            .first()
            .map(|(addr, _, _)| addr.clone())
            .unwrap_or_default();
        let mut outputs = Vec::with_capacity(recipient_outputs.len() + 2);
        let recipient_vout = 0u32;
        for (_, script_pubkey, value_sats) in recipient_outputs {
            outputs.push(TxOutputSpec {
                value_sats,
                script_pubkey,
            });
        }
        if let Some(op_s) = op_return_script {
            outputs.push(TxOutputSpec {
                value_sats: 0,
                script_pubkey: op_s,
            });
        }
        let mut change_vout = None;
        if !is_self_consolidation
            && let Some(ref chg) = change_dest
            && sel.change_sats >= BCH_DUST_FLOOR_SATS
        {
            change_vout = Some(outputs.len() as u32);
            outputs.push(TxOutputSpec {
                value_sats: sel.change_sats,
                script_pubkey: hex::decode(&chg.script_pubkey_hex)
                    .map_err(|e| BchError::InvalidTx(format!("corrupt change script hex: {e}")))?,
            });
        }

        let lock_time = u32::try_from(sanitize_chain_tip(
            self.state.chain_tip,
            self.state.chain_tip,
            self.clock.now_secs(),
            self.state.network,
        ))
        .unwrap_or(0);
        let signed = build_and_sign_p2pkh_tx(&signing_inputs, &outputs, lock_time)?;
        validate_fee_ceiling(sel.fee_sats, signed.size_bytes)?;

        // Prepare synthetic change descriptor (materialized into spendable UTXOs only once accepted).
        let synthetic_change = if is_self_consolidation {
            change_dest.as_ref().map(|chg| SpendableUtxo {
                txid: signed.txid.clone(),
                vout: 0,
                value_sats: sel.send_amount_sats,
                height: 0,
                is_coinbase: false,
                has_cashtokens: false,
                chain: chg.chain,
                hd_index: chg.index,
                cashaddr: chg.cashaddr.clone(),
                script_pubkey_hex: chg.script_pubkey_hex.clone(),
                scripthash: chg.scripthash.clone(),
                synthetic_local: true,
            })
        } else if let (Some(chg), Some(cvout)) = (change_dest.as_ref(), change_vout) {
            Some(SpendableUtxo {
                txid: signed.txid.clone(),
                vout: cvout,
                value_sats: sel.change_sats,
                height: 0,
                is_coinbase: false,
                has_cashtokens: false,
                chain: chg.chain,
                hd_index: chg.index,
                cashaddr: chg.cashaddr.clone(),
                script_pubkey_hex: chg.script_pubkey_hex.clone(),
                scripthash: chg.scripthash.clone(),
                synthetic_local: true,
            })
        } else {
            None
        };

        // Verify Fulcrum handshake/checkpoint BEFORE writing the WAL so a bad/mismatched
        // server never locks UTXOs or advances `next_change_index`.
        let client = FulcrumClient::new(transport);
        client.ensure_handshake(self.state.network).await?;

        // True Write-Ahead Log (WAL): lock spent outpoints, record PendingTxStatus::BroadcastPending
        // with raw_tx_hex, advance change index, and persist BEFORE broadcasting!
        let prev_change_index = self.state.next_change_index;
        let bumped_change = change_dest.is_some();
        for key in &spent_keys {
            self.state.pending_spent_outpoints.insert(key.clone());
        }
        if bumped_change {
            self.state.next_change_index = self.state.next_change_index.saturating_add(1);
            ensure_gap_addresses(&self.master_seed, &mut self.state)?;
        }
        self.state.pending_outgoing.insert(
            signed.txid.clone(),
            PendingBroadcastBchTx {
                txid: signed.txid.clone(),
                // Self-consolidation outputs are already materialized in `synthetic_change`,
                // so external outgoing principal is 0 and `pending_outgoing_sats` counts only
                // `fee_sats` once (preventing 2x fee display).
                amount_sats: if is_self_consolidation {
                    0
                } else {
                    sel.send_amount_sats
                },
                fee_sats: sel.fee_sats,
                recipient_address: primary_recipient,
                recipient_vout,
                spent_outpoints: spent_keys.clone(),
                synthetic_change: synthetic_change.clone(),
                created_at_secs: self.clock.now_secs(),
                local_memo: local_memo.clone(),
                missing_sync_count: 0,
                status: PendingTxStatus::BroadcastPending,
                raw_tx_hex: Some(signed.raw_tx_hex.clone()),
            },
        );
        self.persist().await?;

        match client.broadcast_transaction(&signed.raw_tx_hex).await {
            Ok(broadcast_txid) => {
                if !broadcast_txid.eq_ignore_ascii_case(&signed.txid) {
                    return Err(BchError::BroadcastAmbiguous(format!(
                        "Fulcrum server returned txid {broadcast_txid} != locally signed {}",
                        signed.txid
                    )));
                }
                let auth_txid = signed.txid.clone();
                // Materialize synthetic 0-conf HD change (or consolidation output) immediately
                // so rapid back-to-back tipping works without waiting for Fulcrum re-indexing!
                if let Some(ref synth) = synthetic_change {
                    self.state.utxos.push(synth.clone());
                }
                if let Some(ref memo) = local_memo
                    && !memo.trim().is_empty()
                {
                    self.state
                        .tx_memos
                        .insert(auth_txid.clone(), memo.trim().to_string());
                }
                if let Some(wal) = self.state.pending_outgoing.get_mut(&auth_txid) {
                    wal.status = PendingTxStatus::BroadcastAccepted;
                }
                self.persist().await?;
                Ok(BchSendResult {
                    txid: auth_txid,
                    recipient_vout,
                    amount_sats: sel.send_amount_sats,
                    fee_sats: sel.fee_sats,
                    change_sats: sel.change_sats,
                    change_vout,
                    raw_tx_hex: signed.raw_tx_hex,
                    size_bytes: signed.size_bytes,
                })
            }
            Err(BchError::BroadcastRejected { code, message }) => {
                // Definite pre-mempool rejection: remove WAL entry, release write-ahead spend
                // locks, and roll back `next_change_index` so rejections never exhaust the gap limit!
                self.state.pending_outgoing.remove(&signed.txid);
                for key in &spent_keys {
                    self.state.pending_spent_outpoints.remove(key);
                }
                if bumped_change
                    && self.state.next_change_index == prev_change_index.saturating_add(1)
                {
                    self.state.next_change_index = prev_change_index;
                }
                self.persist().await?;
                Err(BchError::BroadcastRejected { code, message })
            }
            Err(ambiguous) => {
                // Ambiguous transport outcome: mark WAL entry `Ambiguous` and KEEP spend locks
                // active across subsequent syncs until confirmed, rebroadcast, or verified absent!
                if let Some(wal) = self.state.pending_outgoing.get_mut(&signed.txid) {
                    wal.status = PendingTxStatus::Ambiguous;
                }
                self.persist().await?;
                Err(BchError::BroadcastAmbiguous(ambiguous.to_string()))
            }
        }
    }

    /// Sweep all clean (non-CashTokens) BCH UTXOs from a single WIF private key (`5`/`K`/`L`)
    /// into a fresh HD receive address of this wallet.
    pub async fn sweep_wif<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        wif: &str,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchSendResult> {
        let decoded_wif = decode_wif(wif, self.state.network)?;
        let client = FulcrumClient::new(transport);
        let handshake = client.ensure_handshake(self.state.network).await?;
        let safe_tip = sanitize_chain_tip(
            handshake.tip_height,
            self.state.chain_tip,
            self.clock.now_secs(),
            self.state.network,
        );
        let supports_v15_tokens = handshake.protocol_version >= (1, 5);
        let rate = fee_rate_override
            .unwrap_or(self.state.fee_rate_sat_per_byte)
            .clamp(DEFAULT_MIN_FEE_PER_BYTE, MAX_SAFE_FEE_PER_BYTE);
        let per_input_fee = (if decoded_wif.compressed {
            P2PKH_COMPRESSED_INPUT_BYTES
        } else {
            P2PKH_UNCOMPRESSED_INPUT_BYTES
        } as u64)
            .saturating_mul(rate);

        let batches = client
            .batch_list_unspent(std::slice::from_ref(&decoded_wif.scripthash))
            .await?;
        let rows = batches.into_iter().next().unwrap_or_default();
        if rows.is_empty() {
            return Err(BchError::InsufficientFunds {
                available: 0,
                required: BCH_DUST_FLOOR_SATS,
            });
        }

        let mut signing_inputs = Vec::new();
        let mut total_sats = 0u64;
        let mut skipped_tokens = 0usize;
        let mut skipped_immature_coinbase = 0usize;

        for row in rows.into_iter().take(MAX_CONSOLIDATION_INPUTS) {
            if row.value_sats <= per_input_fee {
                continue;
            }
            let mut has_tokens = row.has_token_data;
            let mut is_immature_coinbase = false;
            if !has_tokens {
                match client.get_raw_transaction(&row.txid).await {
                    Ok(parsed) => {
                        if let Some(out) = parsed.outputs.iter().find(|o| o.vout == row.vout)
                            && out.has_cashtokens
                        {
                            has_tokens = true;
                        }
                        if is_coinbase_tx(&parsed) && !is_coinbase_mature(row.height, safe_tip) {
                            is_immature_coinbase = true;
                        }
                    }
                    Err(e) if !supports_v15_tokens => {
                        return Err(BchError::CashTokensProtected(format!(
                            "Aborted WIF sweep: could not verify CashTokens status of {} on Fulcrum < 1.5 ({e})",
                            row.txid
                        )));
                    }
                    Err(_) => {}
                }
            }
            if has_tokens {
                skipped_tokens += 1;
                continue;
            }
            if is_immature_coinbase {
                skipped_immature_coinbase += 1;
                continue;
            }
            total_sats = total_sats
                .checked_add(row.value_sats)
                .ok_or_else(|| BchError::InvalidTx("sweep UTXO value sum overflow".into()))?;
            signing_inputs.push(SigningInputSpec {
                prev_txid: row.txid,
                prev_vout: row.vout,
                value_sats: row.value_sats,
                prev_script_pubkey: decoded_wif.script_pubkey.clone(),
                secret_key: Zeroizing::new(*decoded_wif.secret_key),
                pubkey_bytes: decoded_wif.pubkey_bytes.clone(),
            });
        }

        if signing_inputs.is_empty() {
            if skipped_tokens > 0 {
                return Err(BchError::CashTokensProtected(
                    "All UTXOs on this WIF carry CashTokens and were quarantined to prevent token burn".into(),
                ));
            }
            if skipped_immature_coinbase > 0 {
                return Err(BchError::InvalidTx(format!(
                    "All UTXOs on this WIF are immature coinbase outputs (require {MAINNET_COINBASE_MATURITY} confirmations)"
                )));
            }
            return Err(BchError::InsufficientFunds {
                available: 0,
                required: BCH_DUST_FLOOR_SATS,
            });
        }

        let dest = self.next_fresh_receive_address().await?;
        let dest_script = hex::decode(&dest.script_pubkey_hex)
            .map_err(|e| BchError::InvalidTx(format!("corrupt dest script hex: {e}")))?;

        let est_bytes = estimate_tx_bytes(
            signing_inputs.len(),
            !decoded_wif.compressed,
            &[dest_script.len()],
            false,
        );
        let fee = (est_bytes as u64).saturating_mul(rate);
        validate_fee_ceiling(fee, est_bytes)?;
        let sweep_amount = total_sats.saturating_sub(fee);
        if sweep_amount < BCH_DUST_FLOOR_SATS {
            return Err(BchError::DustOutput {
                amount: sweep_amount,
                dust_floor: BCH_DUST_FLOOR_SATS,
            });
        }

        let lock_time = u32::try_from(safe_tip).unwrap_or(0);
        let signed = build_and_sign_p2pkh_tx(
            &signing_inputs,
            &[TxOutputSpec {
                value_sats: sweep_amount,
                script_pubkey: dest_script.clone(),
            }],
            lock_time,
        )?;
        validate_fee_ceiling(fee, signed.size_bytes)?;

        let txid = client.broadcast_transaction(&signed.raw_tx_hex).await?;
        let synth_utxo = SpendableUtxo {
            txid: txid.clone(),
            vout: 0,
            value_sats: sweep_amount,
            height: 0,
            is_coinbase: false,
            has_cashtokens: false,
            chain: dest.chain,
            hd_index: dest.index,
            cashaddr: dest.cashaddr.clone(),
            script_pubkey_hex: dest.script_pubkey_hex,
            scripthash: dest.scripthash,
            synthetic_local: true,
        };
        self.state.utxos.push(synth_utxo.clone());
        self.state
            .pending_sweeps
            .insert(txid.clone(), (synth_utxo, 0));
        self.state
            .tx_memos
            .insert(txid.clone(), format!("Swept WIF {}", decoded_wif.cashaddr));
        self.persist().await?;

        Ok(BchSendResult {
            txid,
            recipient_vout: 0,
            amount_sats: sweep_amount,
            fee_sats: fee,
            change_sats: 0,
            change_vout: None,
            raw_tx_hex: signed.raw_tx_hex,
            size_bytes: signed.size_bytes,
        })
    }

    /// Sweep all clean (non-CashTokens) BCH UTXOs from an external 12/24-word BIP-39 phrase
    /// (supporting BOTH `m/44'/145'/0'` AND legacy `m/44'/0'/0'`) into this wallet's HD address.
    pub async fn sweep_external_mnemonic<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        external_mnemonic: &str,
        scheme: BchDerivationScheme,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchSendResult> {
        let ext_seed = mnemonic_to_seed(external_mnemonic)?;
        let client = FulcrumClient::new(transport);
        let handshake = client.ensure_handshake(self.state.network).await?;
        let safe_tip = sanitize_chain_tip(
            handshake.tip_height,
            self.state.chain_tip,
            self.clock.now_secs(),
            self.state.network,
        );
        let supports_v15_tokens = handshake.protocol_version >= (1, 5);
        let rate = fee_rate_override
            .unwrap_or(self.state.fee_rate_sat_per_byte)
            .clamp(DEFAULT_MIN_FEE_PER_BYTE, MAX_SAFE_FEE_PER_BYTE);
        let per_input_fee = (P2PKH_COMPRESSED_INPUT_BYTES as u64).saturating_mul(rate);

        let mut signing_inputs = Vec::new();
        let mut total_sats = 0u64;
        let mut skipped_tokens = 0usize;
        let mut skipped_immature_coinbase = 0usize;

        for chain in [BchChain::External, BchChain::Change] {
            let mut cursor: u32 = 0;
            loop {
                let mut addrs = Vec::with_capacity(HD_GAP_LIMIT as usize);
                for offset in 0..HD_GAP_LIMIT {
                    addrs.push(derive_bch_address(
                        &ext_seed,
                        self.state.network,
                        scheme,
                        chain,
                        cursor + offset,
                    )?);
                }
                let shs: Vec<String> = addrs.iter().map(|a| a.scripthash.clone()).collect();
                let hists = client.batch_get_history(&shs).await?;
                let unspents = client.batch_list_unspent(&shs).await?;
                let mut used_in_window = false;

                for ((addr, hist), urows) in addrs
                    .iter()
                    .zip(hists.iter())
                    .zip(unspents)
                {
                    if !hist.is_empty() || !urows.is_empty() {
                        used_in_window = true;
                    }
                    for row in urows {
                        if signing_inputs.len() >= MAX_CONSOLIDATION_INPUTS {
                            break;
                        }
                        if row.value_sats <= per_input_fee {
                            continue;
                        }
                        let mut has_tokens = row.has_token_data;
                        let mut is_immature_coinbase = false;
                        if !has_tokens {
                            match client.get_raw_transaction(&row.txid).await {
                                Ok(parsed) => {
                                    if let Some(out) =
                                        parsed.outputs.iter().find(|o| o.vout == row.vout)
                                        && out.has_cashtokens
                                    {
                                        has_tokens = true;
                                    }
                                    if is_coinbase_tx(&parsed)
                                        && !is_coinbase_mature(row.height, safe_tip)
                                    {
                                        is_immature_coinbase = true;
                                    }
                                }
                                Err(e) if !supports_v15_tokens => {
                                    return Err(BchError::CashTokensProtected(format!(
                                        "Aborted mnemonic sweep: could not verify CashTokens status of {} on Fulcrum < 1.5 ({e})",
                                        row.txid
                                    )));
                                }
                                Err(_) => {}
                            }
                        }
                        if has_tokens {
                            skipped_tokens += 1;
                            continue;
                        }
                        if is_immature_coinbase {
                            skipped_immature_coinbase += 1;
                            continue;
                        }
                        let (sk, pk_bytes) = derive_bch_signing_key(
                            &ext_seed,
                            self.state.network,
                            scheme,
                            addr.chain,
                            addr.index,
                        )?;
                        total_sats = total_sats
                            .checked_add(row.value_sats)
                            .ok_or_else(|| {
                                BchError::InvalidTx("sweep UTXO value sum overflow".into())
                            })?;
                        signing_inputs.push(SigningInputSpec {
                            prev_txid: row.txid,
                            prev_vout: row.vout,
                            value_sats: row.value_sats,
                            prev_script_pubkey: hex::decode(&addr.script_pubkey_hex)
                                .expect("valid script hex"),
                            secret_key: Zeroizing::new(*sk),
                            pubkey_bytes: pk_bytes,
                        });
                    }
                }
                cursor += HD_GAP_LIMIT;
                if !used_in_window || cursor >= 400 || signing_inputs.len() >= MAX_CONSOLIDATION_INPUTS {
                    break;
                }
            }
        }

        if signing_inputs.is_empty() {
            if skipped_tokens > 0 {
                return Err(BchError::CashTokensProtected(
                    "All UTXOs on the source phrase carry CashTokens and were quarantined".into(),
                ));
            }
            if skipped_immature_coinbase > 0 {
                return Err(BchError::InvalidTx(format!(
                    "All UTXOs on the source phrase are immature coinbase outputs (require {MAINNET_COINBASE_MATURITY} confirmations)"
                )));
            }
            return Err(BchError::InsufficientFunds {
                available: 0,
                required: BCH_DUST_FLOOR_SATS,
            });
        }

        let dest = self.next_fresh_receive_address().await?;
        let dest_script = hex::decode(&dest.script_pubkey_hex)
            .map_err(|e| BchError::InvalidTx(format!("corrupt dest script hex: {e}")))?;

        let est_bytes = estimate_tx_bytes(signing_inputs.len(), false, &[dest_script.len()], false);
        let fee = (est_bytes as u64).saturating_mul(rate);
        validate_fee_ceiling(fee, est_bytes)?;
        let sweep_amount = total_sats.saturating_sub(fee);
        if sweep_amount < BCH_DUST_FLOOR_SATS {
            return Err(BchError::DustOutput {
                amount: sweep_amount,
                dust_floor: BCH_DUST_FLOOR_SATS,
            });
        }

        let lock_time = u32::try_from(safe_tip).unwrap_or(0);
        let signed = build_and_sign_p2pkh_tx(
            &signing_inputs,
            &[TxOutputSpec {
                value_sats: sweep_amount,
                script_pubkey: dest_script,
            }],
            lock_time,
        )?;
        validate_fee_ceiling(fee, signed.size_bytes)?;

        let txid = client.broadcast_transaction(&signed.raw_tx_hex).await?;
        let synth_utxo = SpendableUtxo {
            txid: txid.clone(),
            vout: 0,
            value_sats: sweep_amount,
            height: 0,
            is_coinbase: false,
            has_cashtokens: false,
            chain: dest.chain,
            hd_index: dest.index,
            cashaddr: dest.cashaddr,
            script_pubkey_hex: dest.script_pubkey_hex,
            scripthash: dest.scripthash,
            synthetic_local: true,
        };
        self.state.utxos.push(synth_utxo.clone());
        self.state
            .pending_sweeps
            .insert(txid.clone(), (synth_utxo, 0));
        self.state
            .tx_memos
            .insert(txid.clone(), "Swept external BCH recovery phrase".into());
        self.persist().await?;

        Ok(BchSendResult {
            txid,
            recipient_vout: 0,
            amount_sats: sweep_amount,
            fee_sats: fee,
            change_sats: 0,
            change_vout: None,
            raw_tx_hex: signed.raw_tx_hex,
            size_bytes: signed.size_bytes,
        })
    }
}

/// Standalone trust-minimized on-chain BCH payment verifier (shared by feed tip verification
/// AND Marketplace merchant order verification).
///
/// Enforces:
/// - Block `792,772` checkpoint handshake on mainnet
/// - Raw transaction fetch (`verbose = false`) + `reverse(SHA256d(raw)) == txid`
/// - Exact integer satoshi matching against `expected_addresses` (`>= min_sats`)
/// - Fail-closed DSProof check (`double_spend_detected`)
/// - Optional SPV Merkle inclusion verification when confirmed
pub async fn verify_payment_to_address<T: BchFulcrumTransport>(
    transport: &T,
    network: BchNetwork,
    txid: &str,
    expected_addresses: &[String],
    min_sats: u64,
    require_spv_if_confirmed: bool,
) -> BchResult<BchPaymentVerification> {
    let norm_txid = txid.trim().to_ascii_lowercase();
    if norm_txid.len() != 64 || !norm_txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(BchError::InvalidTx("txid must be 64 hex characters".into()));
    }

    let mut target_scripts: Vec<(Vec<u8>, String)> = Vec::new();
    for raw_addr in expected_addresses {
        if let Ok(dec) = parse_cashaddr_with_default_network(raw_addr, network.cashaddr_network()) {
            target_scripts.push((dec.script_pubkey(), dec.electrum_scripthash()));
        }
    }
    if target_scripts.is_empty() {
        return Err(BchError::InvalidAddress(
            "no valid expected CashAddr addresses supplied".into(),
        ));
    }

    let client = FulcrumClient::new(transport);
    let handshake = client.ensure_handshake(network).await?;
    let parsed = client.get_raw_transaction(&norm_txid).await?;

    // Find outputs paying any of `expected_addresses` (excluding CashTokens 0xef outputs).
    let mut best_vout: Option<u32> = None;
    let mut paid_sats: u64 = 0;
    let mut matched_scripthash: Option<String> = None;
    let mut op_return_data: Option<Vec<u8>> = None;

    for out in &parsed.outputs {
        if let Some(ref data) = out.op_return_data
            && (data.starts_with(b"NBT1") || op_return_data.is_none())
        {
            op_return_data = Some(data.clone());
        }
        if out.has_cashtokens {
            continue;
        }
        if let Some((_, sh)) = target_scripts
            .iter()
            .find(|(script, _)| script.as_slice() == out.script_pubkey.as_slice())
        {
            if best_vout.is_none() {
                best_vout = Some(out.vout);
                matched_scripthash = Some(sh.clone());
            }
            paid_sats = paid_sats.saturating_add(out.value_sats);
        }
    }

    let Some(matched_vout) = best_vout else {
        return Err(BchError::InvalidTx(
            "transaction does not pay any expected recipient CashAddr".into(),
        ));
    };
    if paid_sats < min_sats {
        return Err(BchError::InvalidTx(format!(
            "verified on-chain output ({paid_sats} sats) is below minimum ({min_sats} sats)"
        )));
    }

    // Check confirmation height via recipient scripthash history.
    // Fail closed if history lookup errors while `require_spv_if_confirmed` is set so a transient
    // RPC failure cannot silently downgrade a confirmed (or historical) transaction to 0-conf.
    let mut block_height: Option<u64> = None;
    if let Some(sh) = matched_scripthash {
        match client.batch_get_history(&[sh]).await {
            Ok(mut hists) => {
                if let Some(rows) = hists.pop()
                    && let Some(row) = rows.into_iter().find(|r| r.txid == norm_txid)
                    && row.height > 0
                {
                    block_height = Some(row.height as u64);
                }
            }
            Err(e) if require_spv_if_confirmed => {
                return Err(e);
            }
            Err(_) => {}
        }
    }

    let confirmed = block_height.is_some();
    let confirmations = match block_height {
        Some(h) if handshake.tip_height >= h => {
            u32::try_from(handshake.tip_height.saturating_sub(h).saturating_add(1)).unwrap_or(u32::MAX)
        }
        Some(_) => 1,
        None => 0,
    };

    // Check DSProof on 0-conf transactions (fail closed if DSProof detected).
    let double_spend_detected = if !confirmed {
        client.get_dsproof(&norm_txid).await?.is_some()
    } else {
        false
    };

    // Fetch block header timestamp (for anti-replay min_timestamp checks) and verify SPV Merkle
    // proof for confirmed transactions when requested.
    let mut block_time: Option<u64> = None;
    let mut spv_merkle_verified = false;
    if let Some(h) = block_height {
        let hdr = client.get_block_header(h).await?;
        block_time = Some(hdr.timestamp as u64);
        if require_spv_if_confirmed {
            let proof = client.get_merkle_proof(&norm_txid, h).await?;
            spv_merkle_verified =
                verify_spv_merkle_inclusion(&norm_txid, &proof, &hdr.merkle_root_le_hex)?;
            if !spv_merkle_verified {
                return Err(BchError::InvalidTx(
                    "SPV Merkle inclusion proof verification failed".into(),
                ));
            }
        }
    }

    Ok(BchPaymentVerification {
        txid: norm_txid,
        matched_vout,
        paid_sats,
        confirmations,
        confirmed,
        block_height,
        block_time,
        double_spend_detected,
        spv_merkle_verified,
        op_return_data,
    })
}

fn is_coinbase_tx(parsed: &ParsedRawTx) -> bool {
    parsed.inputs.len() == 1
        && parsed.inputs[0].prev_txid == "00".repeat(32)
        && parsed.inputs[0].prev_vout == u32::MAX
}

fn is_coinbase_mature(utxo_height: u64, safe_tip: u64) -> bool {
    utxo_height > 0
        && safe_tip.saturating_sub(utxo_height).saturating_add(1) >= MAINNET_COINBASE_MATURITY
}

/// Reject absurd untrusted `chain_tip` heights from a rogue Fulcrum server so `nLockTime`
/// can never be permanently poisoned into an unmineable future block height or cross Bitcoin's
/// `500_000_000` Unix-timestamp locktime threshold.
/// Mainnet checkpoint height `792_772` was mined on 2023-05-15 (`1_684_150_000` Unix secs).
fn sanitize_chain_tip(candidate: u64, current: u64, now_secs: u64, network: BchNetwork) -> u64 {
    const LOCKTIME_HEIGHT_MAX: u64 = 499_999_999;
    if network != BchNetwork::Mainnet {
        let safe_current = current.min(LOCKTIME_HEIGHT_MAX);
        return if candidate <= LOCKTIME_HEIGHT_MAX {
            candidate.max(safe_current)
        } else {
            safe_current
        };
    }
    const CHECKPOINT_HEIGHT: u64 = 792_772;
    const CHECKPOINT_TIME_SECS: u64 = 1_684_150_000;
    // Allow up to 2x nominal 10-min block rate + 20_000 block buffer since the 2023 checkpoint.
    let elapsed_secs = now_secs.saturating_sub(CHECKPOINT_TIME_SECS);
    let max_plausible = CHECKPOINT_HEIGHT
        .saturating_add(elapsed_secs / 300)
        .saturating_add(20_000)
        .min(LOCKTIME_HEIGHT_MAX);
    let safe_current = if current <= max_plausible {
        current
    } else {
        CHECKPOINT_HEIGHT
    };
    if candidate >= CHECKPOINT_HEIGHT && candidate <= max_plausible {
        candidate.max(safe_current)
    } else {
        safe_current
    }
}

/// Returns `true` only when an Electrum/Fulcrum error message explicitly states a transaction
/// is not in the mempool or blockchain (never matching transient rate-limit / busy errors).
fn is_tx_not_found_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("no such mempool or blockchain transaction")
        || lower.contains("not found")
        || lower.contains("unknown transaction")
        || lower.contains("missing transaction")
}

fn ensure_gap_addresses(master_seed: &[u8; 64], state: &mut BchWalletState) -> BchResult<()> {
    let mut existing: HashMap<(BchChain, u32), DerivedBchAddress> = state
        .derived_addresses
        .iter()
        .cloned()
        .map(|a| ((a.chain, a.index), a))
        .collect();

    let ext_end = state
        .next_receive_index
        .max(state.published_tip_index)
        .saturating_add(HD_GAP_LIMIT);
    let chg_end = state.next_change_index.saturating_add(HD_GAP_LIMIT);

    for idx in 0..ext_end {
        if let std::collections::hash_map::Entry::Vacant(e) =
            existing.entry((BchChain::External, idx))
        {
            let derived = derive_bch_address(
                master_seed,
                state.network,
                BchDerivationScheme::StandardBip44Coin145,
                BchChain::External,
                idx,
            )?;
            e.insert(derived);
        }
    }
    for idx in 0..chg_end {
        if let std::collections::hash_map::Entry::Vacant(e) =
            existing.entry((BchChain::Change, idx))
        {
            let derived = derive_bch_address(
                master_seed,
                state.network,
                BchDerivationScheme::StandardBip44Coin145,
                BchChain::Change,
                idx,
            )?;
            e.insert(derived);
        }
    }

    let mut list: Vec<DerivedBchAddress> = existing.into_values().collect();
    list.sort_by(|a, b| a.chain.cmp(&b.chain).then_with(|| a.index.cmp(&b.index)));
    state.derived_addresses = list;
    Ok(())
}

fn find_or_derive(
    master_seed: &[u8; 64],
    state: &BchWalletState,
    chain: BchChain,
    index: u32,
) -> BchResult<DerivedBchAddress> {
    if let Some(found) = state
        .derived_addresses
        .iter()
        .find(|a| a.chain == chain && a.index == index)
    {
        return Ok(found.clone());
    }
    derive_bch_address(
        master_seed,
        state.network,
        BchDerivationScheme::StandardBip44Coin145,
        chain,
        index,
    )
}

fn compute_tx_net_delta(
    txid: &str,
    tx_cache: &BTreeMap<String, ParsedRawTx>,
    own_scripts: &HashSet<&str>,
) -> (i64, Option<u64>) {
    let Some(tx) = tx_cache.get(txid) else {
        return (0, None);
    };
    let mut outputs_to_us: u64 = 0;
    let mut total_outputs: u64 = 0;
    for out in &tx.outputs {
        total_outputs = total_outputs.saturating_add(out.value_sats);
        let base_script = strip_cashtokens_prefix(&out.script_pubkey);
        let shex = hex::encode(base_script);
        if own_scripts.contains(shex.as_str()) {
            outputs_to_us = outputs_to_us.saturating_add(out.value_sats);
        }
    }

    let mut inputs_from_us: u64 = 0;
    let mut total_inputs: u64 = 0;
    let mut all_inputs_known = !tx.inputs.is_empty();
    for inp in &tx.inputs {
        if let Some(prev) = tx_cache.get(&inp.prev_txid)
            && let Some(prev_out) = prev.outputs.iter().find(|o| o.vout == inp.prev_vout)
        {
            total_inputs = total_inputs.saturating_add(prev_out.value_sats);
            let base_script = strip_cashtokens_prefix(&prev_out.script_pubkey);
            let shex = hex::encode(base_script);
            if own_scripts.contains(shex.as_str()) {
                inputs_from_us = inputs_from_us.saturating_add(prev_out.value_sats);
            }
        } else {
            all_inputs_known = false;
        }
    }

    let fee = if all_inputs_known && total_inputs >= total_outputs {
        Some(total_inputs - total_outputs)
    } else {
        None
    };
    let delta = (outputs_to_us as i128 - inputs_from_us as i128)
        .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
    (delta, fee)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use serde_json::{json, Value};
    use std::sync::Mutex;

    const TEST_MNEMONIC: &str =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    struct MemStorage(Mutex<HashMap<String, Vec<u8>>>);
    #[async_trait(?Send)]
    impl BchStorage for MemStorage {
        async fn load_blob(&self, key: &str) -> BchResult<Option<Vec<u8>>> {
            Ok(self.0.lock().unwrap().get(key).cloned())
        }
        async fn save_blob(&self, key: &str, data: &[u8]) -> BchResult<()> {
            self.0.lock().unwrap().insert(key.to_string(), data.to_vec());
            Ok(())
        }
        async fn delete_blob(&self, key: &str) -> BchResult<()> {
            self.0.lock().unwrap().remove(key);
            Ok(())
        }
    }

    struct FixedClock(u64);
    impl BchClock for FixedClock {
        fn now_secs(&self) -> u64 {
            self.0
        }
    }

    use std::sync::atomic::{AtomicBool, Ordering};
    use crate::fulcrum::FulcrumHandshake;

    struct MockFulcrum {
        fail_listunspent: bool,
        protocol_ver_str: String,
        protocol_ver: (u32, u32),
        version_sent: AtomicBool,
        handshake: Mutex<Option<FulcrumHandshake>>,
        fail_first_broadcast_conflict: Mutex<bool>,
        fail_broadcast_ambiguous: Mutex<bool>,
        fail_broadcast_rejected: Mutex<bool>,
        broadcast_already_known: Mutex<bool>,
        broadcasted: Mutex<Vec<String>>,
        unspents: Mutex<HashMap<String, Vec<Value>>>,
        histories: Mutex<HashMap<String, Vec<Value>>>,
        raw_txs: Mutex<HashMap<String, String>>,
        dsproofs: Mutex<HashSet<String>>,
    }

    impl MockFulcrum {
        fn new() -> Self {
            Self {
                fail_listunspent: false,
                protocol_ver_str: "1.5.2".into(),
                protocol_ver: (1, 5),
                version_sent: AtomicBool::new(false),
                handshake: Mutex::new(None),
                fail_first_broadcast_conflict: Mutex::new(false),
                fail_broadcast_ambiguous: Mutex::new(false),
                fail_broadcast_rejected: Mutex::new(false),
                broadcast_already_known: Mutex::new(false),
                broadcasted: Mutex::new(Vec::new()),
                unspents: Mutex::new(HashMap::new()),
                histories: Mutex::new(HashMap::new()),
                raw_txs: Mutex::new(HashMap::new()),
                dsproofs: Mutex::new(HashSet::new()),
            }
        }

        fn with_protocol_v14() -> Self {
            let mut m = Self::new();
            m.protocol_ver_str = "1.4".into();
            m.protocol_ver = (1, 4);
            m
        }
    }

    #[async_trait(?Send)]
    impl BchFulcrumTransport for MockFulcrum {
        async fn call(&self, method: &str, params: Vec<Value>) -> BchResult<Value> {
            match method {
                "server.version" => {
                    // Enforce real Electrum Cash / Fulcrum rule: duplicate `server.version` is an error!
                    if self.version_sent.swap(true, Ordering::SeqCst) {
                        return Err(BchError::Electrum {
                            method: method.into(),
                            code: Some(1),
                            message: "server.version already sent".into(),
                        });
                    }
                    Ok(json!(["Fulcrum 1.9.1", self.protocol_ver_str]))
                }
                "blockchain.headers.subscribe" => {
                    Ok(json!({ "height": 880_000, "hex": "00".repeat(80) }))
                }
                "blockchain.relayfee" => Ok(json!(0.00001)),
                "blockchain.scripthash.listunspent" => {
                    if self.fail_listunspent {
                        return Err(BchError::Transport("simulated outage".into()));
                    }
                    let sh = params[0].as_str().unwrap_or("");
                    let rows = self
                        .unspents
                        .lock()
                        .unwrap()
                        .get(sh)
                        .cloned()
                        .unwrap_or_default();
                    Ok(Value::Array(rows))
                }
                "blockchain.scripthash.get_history" => {
                    let sh = params[0].as_str().unwrap_or("");
                    let rows = self
                        .histories
                        .lock()
                        .unwrap()
                        .get(sh)
                        .cloned()
                        .unwrap_or_default();
                    Ok(Value::Array(rows))
                }
                "blockchain.transaction.get" => {
                    let txid = params[0].as_str().unwrap_or("");
                    self.raw_txs
                        .lock()
                        .unwrap()
                        .get(txid)
                        .cloned()
                        .map(Value::String)
                        .ok_or_else(|| BchError::Electrum {
                            method: method.into(),
                            code: Some(-5),
                            message: "tx not found".into(),
                        })
                }
                "blockchain.transaction.broadcast" => {
                    if *self.fail_broadcast_ambiguous.lock().unwrap() {
                        return Err(BchError::Transport("RPC timed out after 15s".into()));
                    }
                    if *self.fail_broadcast_rejected.lock().unwrap() {
                        return Err(BchError::Electrum {
                            method: method.into(),
                            code: Some(-26),
                            message: "dust".into(),
                        });
                    }
                    if *self.broadcast_already_known.lock().unwrap() {
                        return Err(BchError::Electrum {
                            method: method.into(),
                            code: Some(-27),
                            message: "txn-already-in-mempool".into(),
                        });
                    }
                    let mut fail_once = self.fail_first_broadcast_conflict.lock().unwrap();
                    if *fail_once {
                        *fail_once = false;
                        return Err(BchError::Electrum {
                            method: method.into(),
                            code: Some(18),
                            message: "txn-mempool-conflict (code 18)".into(),
                        });
                    }
                    let raw_hex = params[0].as_str().unwrap().to_string();
                    let parsed = crate::tx::parse_raw_tx_hex(&raw_hex, None)?;
                    self.broadcasted.lock().unwrap().push(parsed.txid.clone());
                    self.raw_txs
                        .lock()
                        .unwrap()
                        .insert(parsed.txid.clone(), raw_hex);
                    Ok(Value::String(parsed.txid))
                }
                "blockchain.transaction.dsproof.get" => {
                    let txid = params[0].as_str().unwrap_or("");
                    if self.dsproofs.lock().unwrap().contains(txid) {
                        Ok(json!({ "dspid": "ff".repeat(32), "txid": txid }))
                    } else {
                        Ok(Value::Null)
                    }
                }
                _ => Ok(Value::Null),
            }
        }

        fn server_protocol_version(&self) -> (u32, u32) {
            self.handshake
                .lock()
                .unwrap()
                .as_ref()
                .map(|h| h.protocol_version)
                .unwrap_or(self.protocol_ver)
        }

        fn handshake_info(&self) -> Option<FulcrumHandshake> {
            self.handshake.lock().unwrap().clone()
        }

        fn set_handshake_info(&self, handshake: FulcrumHandshake) {
            *self.handshake.lock().unwrap() = Some(handshake);
        }

        fn update_tip_height(&self, tip_height: u64) {
            if let Some(ref mut hs) = *self.handshake.lock().unwrap()
                && tip_height > hs.tip_height
            {
                hs.tip_height = tip_height;
            }
        }

        fn server_url(&self) -> &str {
            "wss://mock.fulcrum:50004"
        }
    }

    #[tokio::test]
    async fn rapid_chained_0conf_tips_and_atomic_sync_preserve_balance() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_700_000_000));
        // Use Chipnet in mock so we don't need the real mainnet 792,772 block header bytes
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_test",
            storage.clone(),
            clock.clone(),
        )
        .await
        .unwrap();

        let recv0 = engine.current_receive_address().unwrap();
        let recv1 = derive_bch_address(
            &mnemonic_to_seed(TEST_MNEMONIC).unwrap(),
            BchNetwork::Chipnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            1,
        )
        .unwrap();

        let mock = MockFulcrum::new();
        mock.unspents.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![json!({
                "tx_hash": "11".repeat(32),
                "tx_pos": 0,
                "value": 50_000,
                "height": 879_990
            })],
        );

        let bal = engine.sync(&mock).await.unwrap();
        assert_eq!(bal.spendable_sats, 50_000);

        // Tip #1: spends confirmed UTXO, materializes synthetic 0-conf change immediately
        let r1 = engine
            .send(&mock, &recv1.cashaddr, 5_000, None, Some("local memo".into()), None)
            .await
            .unwrap();
        assert_eq!(r1.amount_sats, 5_000);
        assert!(r1.change_sats > 40_000);

        // Tip #2 immediately after WITHOUT waiting for Fulcrum to re-index change!
        let r2 = engine
            .send(&mock, &recv1.cashaddr, 5_000, None, None, None)
            .await
            .unwrap();
        assert_ne!(r1.txid, r2.txid);
        assert_eq!(mock.broadcasted.lock().unwrap().len(), 2);

        // Verify payment via standalone verifier + DSProof fail-closed behavior
        let verified = verify_payment_to_address(
            &mock,
            BchNetwork::Chipnet,
            &r1.txid,
            std::slice::from_ref(&recv1.cashaddr),
            546,
            false,
        )
        .await
        .unwrap();
        assert_eq!(verified.paid_sats, 5_000);
        assert!(!verified.double_spend_detected);

        mock.dsproofs.lock().unwrap().insert(r1.txid.clone());
        let ds_ver = verify_payment_to_address(
            &mock,
            BchNetwork::Chipnet,
            &r1.txid,
            std::slice::from_ref(&recv1.cashaddr),
            546,
            false,
        )
        .await
        .unwrap();
        assert!(ds_ver.double_spend_detected);

        // Transient Fulcrum outage during sync MUST NOT zero out balance
        let mut failing_mock = MockFulcrum::new();
        failing_mock.fail_listunspent = true;
        let before = engine.balance_summary().spendable_sats;
        assert!(before > 30_000);
        assert!(engine.sync(&failing_mock).await.is_err());
        assert_eq!(engine.balance_summary().spendable_sats, before);
    }

    #[tokio::test]
    async fn persistent_transport_never_sends_duplicate_server_version() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_700_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_handshake_test",
            storage,
            clock,
        )
        .await
        .unwrap();

        let recv0 = engine.current_receive_address().unwrap();
        let recv1 = derive_bch_address(
            &mnemonic_to_seed(TEST_MNEMONIC).unwrap(),
            BchNetwork::Chipnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            1,
        )
        .unwrap();

        let mock = MockFulcrum::new();
        mock.unspents.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![json!({
                "tx_hash": "22".repeat(32),
                "tx_pos": 0,
                "value": 30_000,
                "height": 879_990
            })],
        );

        // Simulate connect-time handshake (just like FulcrumWssTransport::connect_and_verify_server).
        let client = FulcrumClient::new(&mock);
        let hs = client.ensure_handshake(BchNetwork::Chipnet).await.unwrap();
        assert_eq!(hs.protocol_version, (1, 5));

        // Multiple subsequent engine operations on the SAME persistent transport MUST succeed
        // without re-sending `server.version` (MockFulcrum fails hard on any 2nd call).
        engine.sync(&mock).await.unwrap();
        engine.full_rescan(&mock).await.unwrap();
        let sent = engine
            .send(&mock, &recv1.cashaddr, 5_000, None, None, None)
            .await
            .unwrap();
        engine.sync(&mock).await.unwrap();
        let ver = verify_payment_to_address(
            &mock,
            BchNetwork::Chipnet,
            &sent.txid,
            std::slice::from_ref(&recv1.cashaddr),
            546,
            false,
        )
        .await
        .unwrap();
        assert_eq!(ver.paid_sats, 5_000);
    }

    #[tokio::test]
    async fn ambiguous_broadcast_preserves_locks_across_sync_and_supports_recovery() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_700_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_wal_test",
            storage,
            clock,
        )
        .await
        .unwrap();

        let recv0 = engine.current_receive_address().unwrap();
        let recv1 = derive_bch_address(
            &mnemonic_to_seed(TEST_MNEMONIC).unwrap(),
            BchNetwork::Chipnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            1,
        )
        .unwrap();

        let mock = MockFulcrum::new();
        let funding_txid = "33".repeat(32);
        mock.unspents.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![json!({
                "tx_hash": funding_txid,
                "tx_pos": 0,
                "value": 40_000,
                "height": 879_990
            })],
        );
        engine.sync(&mock).await.unwrap();
        assert_eq!(engine.state().next_change_index, 0);

        // 1. Definite rejection MUST release locks AND roll back next_change_index.
        *mock.fail_broadcast_rejected.lock().unwrap() = true;
        let rej = engine
            .send(&mock, &recv1.cashaddr, 5_000, None, None, None)
            .await;
        assert!(matches!(rej, Err(BchError::BroadcastRejected { .. })));
        assert!(engine.state().pending_spent_outpoints.is_empty());
        assert!(engine.state().pending_outgoing.is_empty());
        assert_eq!(engine.state().next_change_index, 0);
        *mock.fail_broadcast_rejected.lock().unwrap() = false;

        // 2. Ambiguous timeout MUST record Ambiguous WAL entry and KEEP locks across sync().
        *mock.fail_broadcast_ambiguous.lock().unwrap() = true;
        let amb = engine
            .send(&mock, &recv1.cashaddr, 5_000, None, None, None)
            .await;
        assert!(matches!(amb, Err(BchError::BroadcastAmbiguous(_))));
        assert_eq!(engine.state().pending_outgoing.len(), 1);
        let (amb_txid, wal) = engine.state().pending_outgoing.iter().next().unwrap();
        let amb_txid = amb_txid.clone();
        assert_eq!(wal.status, PendingTxStatus::Ambiguous);
        assert!(wal.raw_tx_hex.is_some());
        assert_eq!(engine.state().pending_spent_outpoints.len(), 1);

        // Even after repeated sync() calls while server hasn't seen it, spend locks MUST stay active!
        engine.sync(&mock).await.unwrap();
        engine.sync(&mock).await.unwrap();
        assert_eq!(engine.state().pending_spent_outpoints.len(), 1);
        assert_eq!(engine.balance_summary().spendable_sats, 0);

        // 3. Rebroadcast stored WAL raw tx succeeds cleanly once server recovers!
        *mock.fail_broadcast_ambiguous.lock().unwrap() = false;
        let rebroadcasted = engine.rebroadcast_pending_tx(&mock, &amb_txid).await.unwrap();
        assert_eq!(rebroadcasted, amb_txid);
        assert_eq!(
            engine.state().pending_outgoing.get(&amb_txid).unwrap().status,
            PendingTxStatus::BroadcastAccepted
        );
        assert!(engine.balance_summary().spendable_sats > 30_000);

        // 4. Attempting to release a tx that IS on the server must refuse (Ok(false)).
        assert!(!engine.release_ambiguous_tx(&mock, &amb_txid).await.unwrap());

        // 5. "txn-already-in-mempool" treated as accepted (not rejected!).
        *mock.broadcast_already_known.lock().unwrap() = true;
        let already_ok = engine
            .send(&mock, &recv1.cashaddr, 5_000, None, None, None)
            .await
            .unwrap();
        assert_eq!(already_ok.amount_sats, 5_000);
        *mock.broadcast_already_known.lock().unwrap() = false;
    }

    #[tokio::test]
    async fn fulcrum_v14_missing_raw_tx_quarantines_cashtokens_fail_closed() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_700_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_fail_closed_tokens",
            storage,
            clock,
        )
        .await
        .unwrap();

        let recv0 = engine.current_receive_address().unwrap();
        let mock = MockFulcrum::with_protocol_v14();
        mock.unspents.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![json!({
                "tx_hash": "44".repeat(32),
                "tx_pos": 0,
                "value": 25_000,
                "height": 879_990
            })],
        );

        // Raw tx for "44"x32 is NOT in mock.raw_txs -> on Fulcrum < 1.5, sync MUST fail closed
        // and quarantine the UTXO rather than treating it as spendable!
        let bal = engine.sync(&mock).await.unwrap();
        assert_eq!(bal.spendable_sats, 0);
        assert_eq!(bal.cashtokens_utxo_count, 1);
        assert_eq!(bal.cashtokens_quarantined_sats, 25_000);
    }

    #[tokio::test]
    async fn watched_scripthashes_prioritizes_tip_address_and_send_many_works() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_700_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_prio_and_many",
            storage,
            clock,
        )
        .await
        .unwrap();

        // Advance indices well past 100 addresses total.
        for _ in 0..70 {
            let _ = engine.next_fresh_receive_address().await.unwrap();
        }
        let tip_sh = engine.published_tip_address().unwrap().scripthash;
        let watched = engine.watched_scripthashes();
        assert!(watched.len() > 100);
        assert_eq!(
            watched[0], tip_sh,
            "published tip address MUST remain at priority index 0"
        );

        // Multi-output send_many pays two recipients in one tx.
        let mock = MockFulcrum::new();
        let recv0 = engine.published_tip_address().unwrap();
        let r1 = derive_bch_address(
            &mnemonic_to_seed(TEST_MNEMONIC).unwrap(),
            BchNetwork::Chipnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            1,
        )
        .unwrap();
        let r2 = derive_bch_address(
            &mnemonic_to_seed(TEST_MNEMONIC).unwrap(),
            BchNetwork::Chipnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            2,
        )
        .unwrap();
        mock.unspents.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![json!({
                "tx_hash": "55".repeat(32),
                "tx_pos": 0,
                "value": 50_000,
                "height": 879_990
            })],
        );
        engine.sync(&mock).await.unwrap();
        let res = engine
            .send_many(
                &mock,
                &[
                    BchOutputRecipient {
                        cashaddr: r1.cashaddr.clone(),
                        amount_sats: 6_000,
                    },
                    BchOutputRecipient {
                        cashaddr: r2.cashaddr.clone(),
                        amount_sats: 4_000,
                    },
                ],
                None,
                Some("split tip".into()),
                None,
            )
            .await
            .unwrap();
        assert_eq!(res.amount_sats, 10_000);
        let parsed = crate::tx::parse_raw_tx_hex(&res.raw_tx_hex, Some(&res.txid)).unwrap();
        assert_eq!(parsed.outputs.len(), 3); // r1 + r2 + change
        assert_eq!(parsed.outputs[0].value_sats, 6_000);
        assert_eq!(parsed.outputs[1].value_sats, 4_000);
    }

    #[test]
    fn strip_cashtokens_prefix_recovers_underlying_p2pkh_and_skips_dust_in_send_max() {
        let p2pkh = vec![0x76, 0xa9, 0x14, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 0x88, 0xac];
        let mut token_script = vec![0xef];
        token_script.extend_from_slice(&[0xab; 32]); // category
        token_script.push(0x50); // HAS_COMMITMENT (0x40) | HAS_AMOUNT (0x10)
        token_script.push(3); // commitment len
        token_script.extend_from_slice(&[0x01, 0x02, 0x03]);
        token_script.push(100); // fungible amount
        token_script.extend_from_slice(&p2pkh);
        assert_eq!(strip_cashtokens_prefix(&token_script), p2pkh.as_slice());

        // Dust input (100 sats <= 148 * 1) must be excluded from send_max.
        let mk_utxo = |vout: u32, value_sats: u64| SpendableUtxo {
            txid: "66".repeat(32),
            vout,
            value_sats,
            height: 800_000,
            is_coinbase: false,
            has_cashtokens: false,
            chain: BchChain::External,
            hd_index: 0,
            cashaddr: String::new(),
            script_pubkey_hex: String::new(),
            scripthash: String::new(),
            synthetic_local: false,
        };
        let utxos = vec![mk_utxo(0, 10_000), mk_utxo(1, 100)];
        let sel = select_coins_send_max(&utxos, &BTreeSet::new(), &BTreeSet::new(), 880_000, &[25], 1)
            .unwrap();
        assert_eq!(sel.selected.len(), 1);
        assert_eq!(sel.selected[0].vout, 0);
    }

    #[tokio::test]
    async fn sync_preserves_spend_locks_and_synthetic_change_on_history_unspent_toctou() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_700_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_toctou_sync_test",
            storage,
            clock,
        )
        .await
        .unwrap();

        let recv0 = engine.current_receive_address().unwrap();
        let recv1 = derive_bch_address(
            &mnemonic_to_seed(TEST_MNEMONIC).unwrap(),
            BchNetwork::Chipnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            1,
        )
        .unwrap();

        let funding_txid = "77".repeat(32);
        let funding_op = outpoint_key(&funding_txid, 0);
        let mock = MockFulcrum::new();
        mock.unspents.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![json!({
                "tx_hash": funding_txid,
                "tx_pos": 0,
                "value": 50_000,
                "height": 879_990
            })],
        );
        engine.sync(&mock).await.unwrap();

        // Broadcast two chained 0-conf tips: r1 spends funding_op -> creates change1;
        // r2 spends change1 -> creates change2.
        let r1 = engine
            .send(&mock, &recv1.cashaddr, 5_000, None, None, None)
            .await
            .unwrap();
        let r2 = engine
            .send(&mock, &recv1.cashaddr, 4_000, None, None, None)
            .await
            .unwrap();
        let expected_spendable = engine.balance_summary().spendable_sats;
        assert_eq!(expected_spendable, r2.change_sats);

        // Simulate Fulcrum TOCTOU: `get_history` ALREADY sees both r1 (confirmed!) and r2
        // (mempool height 0), while `listunspent` STILL returns the stale funding_op and lacks
        // both change1 and change2!
        mock.histories.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![
                json!({ "tx_hash": r1.txid, "height": 880_001 }),
                json!({ "tx_hash": r2.txid, "height": 0 }),
            ],
        );

        let bal = engine.sync(&mock).await.unwrap();
        assert_eq!(
            bal.spendable_sats, expected_spendable,
            "TOCTOU sync must preserve exact synthetic change balance and never unlock stale spent inputs"
        );
        assert!(
            engine.state().pending_spent_outpoints.contains(&funding_op),
            "stale spent funding input must remain locked while listunspent still returns it"
        );
        assert!(
            engine.state().pending_outgoing.contains_key(&r1.txid)
                && engine.state().pending_outgoing.contains_key(&r2.txid),
            "unreflected pending transactions must remain tracked until listunspent catches up"
        );

        // Now Fulcrum's `listunspent` catches up: funding_op is gone, r2's change output is indexed,
        // and both r1 and r2 are confirmed.
        let change2_utxo = engine
            .state()
            .pending_outgoing
            .get(&r2.txid)
            .and_then(|p| p.synthetic_change.clone())
            .expect("r2 synthetic change present");
        mock.unspents.lock().unwrap().remove(&recv0.scripthash);
        mock.unspents.lock().unwrap().insert(
            change2_utxo.scripthash.clone(),
            vec![json!({
                "tx_hash": change2_utxo.txid,
                "tx_pos": change2_utxo.vout,
                "value": change2_utxo.value_sats,
                "height": 880_002
            })],
        );
        mock.histories.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![
                json!({ "tx_hash": r1.txid, "height": 880_001 }),
                json!({ "tx_hash": r2.txid, "height": 880_002 }),
            ],
        );

        let settled_bal = engine.sync(&mock).await.unwrap();
        assert_eq!(settled_bal.spendable_sats, expected_spendable);
        assert!(engine.state().pending_spent_outpoints.is_empty());
        assert!(engine.state().pending_outgoing.is_empty());
    }

    #[tokio::test]
    async fn self_consolidation_pending_outgoing_counts_fee_once_and_sweep_hardens_locktime_and_coinbase() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_750_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_p2_27_test",
            storage,
            clock,
        )
        .await
        .unwrap();

        let recv0 = engine.current_receive_address().unwrap();
        let mock = MockFulcrum::new();
        mock.unspents.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![
                json!({ "tx_hash": "81".repeat(32), "tx_pos": 0, "value": 5_000, "height": 879_990 }),
                json!({ "tx_hash": "82".repeat(32), "tx_pos": 0, "value": 6_000, "height": 879_991 }),
            ],
        );
        engine.sync(&mock).await.unwrap();

        // 1. Self-consolidation must report 1x fee (NOT 2x fee!) in pending_outgoing_sats.
        let cons = engine.consolidate_utxos(&mock, Some(1)).await.unwrap();
        let bal = engine.balance_summary();
        assert_eq!(
            bal.pending_outgoing_sats, cons.fee_sats,
            "self-consolidation pending_outgoing_sats must equal 1x fee"
        );
        let wal = engine.state().pending_outgoing.get(&cons.txid).unwrap();
        assert_eq!(wal.amount_sats, 0);
        assert_eq!(wal.fee_sats, cons.fee_sats);

        // 2. sanitize_chain_tip caps lock_time strictly below 500_000_000 on every network.
        assert!(
            sanitize_chain_tip(600_000_000, 880_000, 1_750_000_000, BchNetwork::Chipnet)
                < 500_000_000
        );
        assert!(
            sanitize_chain_tip(600_000_000, 880_000, 1_750_000_000, BchNetwork::Mainnet)
                < 500_000_000
        );

        // 3. Sweep rejects immature coinbase UTXOs (< 100 confs) and sanitizes absurd tip_height
        //    in nLockTime.
        // Build a valid compressed testnet/chipnet WIF via `bitcoin::PrivateKey`.
        let wif_sk = bitcoin::secp256k1::SecretKey::from_slice(&[0x42u8; 32]).unwrap();
        let wif = bitcoin::PrivateKey::new(wif_sk, bitcoin::Network::Testnet).to_wif();
        let decoded_wif = decode_wif(&wif, BchNetwork::Chipnet).unwrap();

        // Craft a minimal valid serialized coinbase transaction paying `decoded_wif.script_pubkey`.
        let mut raw_cb = Vec::new();
        raw_cb.extend_from_slice(&2i32.to_le_bytes()); // version
        raw_cb.push(1); // 1 input
        raw_cb.extend_from_slice(&[0u8; 32]); // null prev_txid
        raw_cb.extend_from_slice(&u32::MAX.to_le_bytes()); // coinbase vout 0xffffffff
        raw_cb.push(4); // scriptSig len
        raw_cb.extend_from_slice(&[0x03, 0x01, 0x02, 0x03]); // dummy coinbase scriptSig
        raw_cb.extend_from_slice(&u32::MAX.to_le_bytes()); // sequence
        raw_cb.push(1); // 1 output
        raw_cb.extend_from_slice(&50_000u64.to_le_bytes()); // value
        raw_cb.push(decoded_wif.script_pubkey.len() as u8);
        raw_cb.extend_from_slice(&decoded_wif.script_pubkey);
        raw_cb.extend_from_slice(&0u32.to_le_bytes()); // locktime
        let cb_hex = hex::encode(&raw_cb);
        let cb_txid = crate::tx::compute_txid_hex(&raw_cb);

        let sweep_mock = MockFulcrum::new();
        // Inject absurd tip_height > 500_000_000 into cached handshake to verify nLockTime sanitization.
        *sweep_mock.handshake.lock().unwrap() = Some(FulcrumHandshake {
            server_software: "Fulcrum 1.9.1".into(),
            protocol_version: (1, 5),
            tip_height: 999_999_999,
            tip_hash: None,
            checkpoint_verified: true,
        });
        sweep_mock
            .raw_txs
            .lock()
            .unwrap()
            .insert(cb_txid.clone(), cb_hex);
        // Coinbase mined at height 879_950 while engine.state.chain_tip is 880_000 -> 51 confs (< 100!).
        sweep_mock.unspents.lock().unwrap().insert(
            decoded_wif.scripthash.clone(),
            vec![json!({
                "tx_hash": cb_txid,
                "tx_pos": 0,
                "value": 50_000,
                "height": 879_950
            })],
        );

        let immature_err = engine.sweep_wif(&sweep_mock, &wif, Some(1)).await;
        assert!(
            matches!(immature_err, Err(BchError::InvalidTx(ref msg)) if msg.contains("immature coinbase")),
            "immature coinbase UTXO must be rejected during sweep, got: {immature_err:?}"
        );

        // Once the same coinbase reaches >= 100 confirmations (height 879_800 vs tip 880_000),
        // sweep succeeds AND nLockTime is sanitized below 500_000_000!
        sweep_mock.unspents.lock().unwrap().insert(
            decoded_wif.scripthash.clone(),
            vec![json!({
                "tx_hash": cb_txid,
                "tx_pos": 0,
                "value": 50_000,
                "height": 879_800
            })],
        );
        let swept = engine.sweep_wif(&sweep_mock, &wif, Some(1)).await.unwrap();
        let parsed_swept =
            crate::tx::parse_raw_tx_hex(&swept.raw_tx_hex, Some(&swept.txid)).unwrap();
        assert_eq!(
            parsed_swept.lock_time, 880_000,
            "poisoned handshake.tip_height must be sanitized before setting nLockTime"
        );
    }
}
