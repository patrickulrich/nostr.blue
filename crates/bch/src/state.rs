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
    bch_dust_floor_for_script_len, parse_cashaddr_with_default_network, BCH_DUST_FLOOR_SATS,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::coin_selection::{
    estimate_tx_bytes_with_scheme, outpoint_key, select_coins_for_consolidation_with_scheme,
    select_coins_many_with_scheme, select_coins_send_max_with_scheme, select_coins_with_scheme,
    validate_fee_ceiling, BchSigScheme, SpendableUtxo, DEFAULT_MIN_FEE_PER_BYTE,
    MAINNET_COINBASE_MATURITY, MAX_CONSOLIDATION_INPUTS, MAX_SAFE_FEE_PER_BYTE,
    UTXO_CONSOLIDATION_HINT_THRESHOLD,
};
use crate::crypto_envelope::{open_json, seal_json};
use crate::error::{BchError, BchResult};
use crate::fulcrum::{
    is_electrum_method_not_found, max_plausible_chain_tip, verify_spv_merkle_inclusion,
    BchDsProof, BlockHeaderInfo, FulcrumClient, BCH_CHECKPOINT_HEIGHT,
    CURATED_FULCRUM_MAINNET_SERVERS,
};
use crate::hd::{
    decode_wif, mnemonic_to_seed, BchAccountDeriver, BchChain, BchDerivationScheme, BchNetwork,
    DerivedBchAddress, HD_GAP_LIMIT,
};
use crate::headers::{BchHeaderChain, HEADER_CHUNK_LEN};
use crate::traits::{BchClock, BchFulcrumTransport, BchHeaderStorage, BchStorage};
use crate::tx::{
    build_and_sign_p2pkh_tx_with_scheme, encode_op_return_script,
    extract_p2pkh_script_pubkey_from_scriptsig, strip_cashtokens_prefix, ParsedRawTx,
    SigningInputSpec, TxOutputSpec, MAX_STANDARD_BCH_TX_BYTES,
};

const BCH_STORAGE_DOMAIN: &str = "bch_state_v1";
const MAX_TX_CACHE_ENTRIES: usize = 2_000;
const MAX_HEADER_CACHE_ENTRIES: usize = 1_000;
const MAX_SYNTHETIC_MISSING_SYNCS: u32 = 3;
/// Maximum iterative BIP-44 gap-expansion rounds inside a single `sync()` call (20 * 20 = 400 addresses).
const MAX_SYNC_GAP_ROUNDS: usize = 20;
/// Maximum batched own/ambiguous parent input transaction fetches per `sync()`.
const MAX_OWN_PARENT_FETCHES_PER_SYNC: usize = 200;
/// Maximum concurrent 0-conf Double-Spend Proof push subscriptions per connection.
const MAX_DSPROOF_SUBSCRIPTIONS: usize = 50;

pub use nostrblue_protocol::bch_types::{
    BchBalanceSummary, BchFeeEstimate, BchHeaderSyncStatus, BchHistoryEntry, BchOutputRecipient,
    BchPaymentVerification, BchProjectedSnapshot, BchSendResult, BchSweepRemainder,
    PendingBroadcastBchTx, PendingTxStatus, StrandedTipReceipt,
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
    /// Opt-in BCH 2019-05-15 65-byte Schnorr signature preference (default `false`).
    #[serde(default)]
    pub use_schnorr_signatures: bool,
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
            use_schnorr_signatures: false,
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
        let pending_outgoing_sats: u64 = self
            .pending_outgoing
            .values()
            .filter(|p| !p.is_sweep)
            .fold(0u64, |acc, p| {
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
///
/// Implements a redacted [`std::fmt::Debug`] so master seed and extended private key material
/// are never leaked in logs or panic messages.
pub struct BchWalletEngine<S: BchStorage, C: BchClock> {
    master_seed: Zeroizing<[u8; 64]>,
    account_deriver: BchAccountDeriver,
    storage_key: String,
    storage: Arc<S>,
    clock: Arc<C>,
    state: BchWalletState,
}

impl<S: BchStorage, C: BchClock> std::fmt::Debug for BchWalletEngine<S, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BchWalletEngine")
            .field("master_seed", &"[REDACTED]")
            .field("account_deriver", &self.account_deriver)
            .field("storage_key", &self.storage_key)
            .field("network", &self.state.network)
            .field("chain_tip", &self.state.chain_tip)
            .finish()
    }
}

struct SweepTxSpec {
    signing_inputs: Vec<SigningInputSpec>,
    total_sats: u64,
    uncompressed_inputs: bool,
    sig_scheme: BchSigScheme,
    rate: u64,
    safe_tip: u64,
    context_label: &'static str,
    local_memo: String,
    sweep_remainder: BchSweepRemainder,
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
        let account_deriver = BchAccountDeriver::from_seed(
            &master_seed,
            network,
            BchDerivationScheme::StandardBip44Coin145,
        )?;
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

        ensure_gap_addresses(&account_deriver, &mut state)?;
        let engine = Self {
            master_seed,
            account_deriver,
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
        Ok(self.account_deriver.account_xpub())
    }

    pub fn current_receive_address(&self) -> BchResult<DerivedBchAddress> {
        find_or_derive(
            &self.account_deriver,
            &self.state,
            BchChain::External,
            self.state.next_receive_index,
        )
    }

    pub fn published_tip_address(&self) -> BchResult<DerivedBchAddress> {
        find_or_derive(
            &self.account_deriver,
            &self.state,
            BchChain::External,
            self.state.published_tip_index,
        )
    }

    /// Advance to the next fresh unused receive address and persist.
    pub async fn next_fresh_receive_address(&mut self) -> BchResult<DerivedBchAddress> {
        self.state.next_receive_index = self.state.next_receive_index.saturating_add(1);
        ensure_gap_addresses(&self.account_deriver, &mut self.state)?;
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
        ensure_gap_addresses(&self.account_deriver, &mut self.state)?;
        let addr = self.published_tip_address()?;
        self.persist().await?;
        Ok(addr)
    }

    /// Return priority-ordered active unconfirmed (0-conf) wallet transaction IDs for live
    /// `blockchain.transaction.dsproof.subscribe` / `unsubscribe` monitoring (capped at 50).
    pub fn unconfirmed_txids(&self) -> Vec<String> {
        let mut ordered = Vec::new();
        let mut seen = HashSet::new();
        let mut push_unique = |txid: &str| {
            if ordered.len() >= MAX_DSPROOF_SUBSCRIPTIONS {
                return;
            }
            let norm = txid.trim().to_ascii_lowercase();
            if norm.len() == 64
                && norm.bytes().all(|b| b.is_ascii_hexdigit())
                && seen.insert(norm.clone())
            {
                ordered.push(norm);
            }
        };

        for txid in self.state.pending_outgoing.keys() {
            push_unique(txid);
        }
        for txid in self.state.pending_sweeps.keys() {
            push_unique(txid);
        }
        for entry in self.state.history.iter().filter(|h| !h.confirmed) {
            push_unique(&entry.txid);
        }
        for utxo in self.state.utxos.iter().filter(|u| !u.is_confirmed()) {
            push_unique(&utxo.txid);
        }
        ordered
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

    /// Discard cached block header metadata strictly above `fork_height` after a verified
    /// SPV header-chain reorganization so stale orphaned timestamps are replaced on next sync.
    pub async fn invalidate_headers_above(&mut self, fork_height: u64) -> BchResult<()> {
        let prev_len = self.state.block_headers.len();
        self.state.block_headers.retain(|&h, _| h <= fork_height);
        if self.state.chain_tip > fork_height {
            self.state.chain_tip = fork_height;
        }
        if self.state.block_headers.len() != prev_len {
            self.persist().await?;
        }
        Ok(())
    }

    /// Update `chain_tip` directly from a cryptographically verified SPV header-chain tip.
    pub fn apply_verified_header_tip(&mut self, verified_tip: u64) {
        if verified_tip > 0 {
            self.state.chain_tip = verified_tip;
        }
    }

    /// Estimate exact multi-input fee for sending `amount_sats` to `recipient_cashaddr` (ECDSA default).
    pub fn estimate_fee(
        &self,
        recipient_cashaddr: &str,
        amount_sats: u64,
        op_return_data: Option<&[u8]>,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchFeeEstimate> {
        self.estimate_fee_with_scheme(
            recipient_cashaddr,
            amount_sats,
            op_return_data,
            fee_rate_override,
            BchSigScheme::Ecdsa,
        )
    }

    /// Estimate exact multi-input fee for sending `amount_sats` with explicit [`BchSigScheme`].
    pub fn estimate_fee_with_scheme(
        &self,
        recipient_cashaddr: &str,
        amount_sats: u64,
        op_return_data: Option<&[u8]>,
        fee_rate_override: Option<u64>,
        sig_scheme: BchSigScheme,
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
        let sel = select_coins_with_scheme(
            &self.state.utxos,
            &self.state.frozen_outpoints,
            &self.state.pending_spent_outpoints,
            self.state.chain_tip,
            amount_sats,
            &out_lens,
            rate,
            sig_scheme,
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

    /// Estimate exact multi-input `Send Max` sweeping all spendable non-token UTXOs (ECDSA default).
    pub fn estimate_send_max(
        &self,
        recipient_cashaddr: &str,
        op_return_data: Option<&[u8]>,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchFeeEstimate> {
        self.estimate_send_max_with_scheme(
            recipient_cashaddr,
            op_return_data,
            fee_rate_override,
            BchSigScheme::Ecdsa,
        )
    }

    /// Estimate exact multi-input `Send Max` with explicit [`BchSigScheme`].
    pub fn estimate_send_max_with_scheme(
        &self,
        recipient_cashaddr: &str,
        op_return_data: Option<&[u8]>,
        fee_rate_override: Option<u64>,
        sig_scheme: BchSigScheme,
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
        let sel = select_coins_send_max_with_scheme(
            &self.state.utxos,
            &self.state.frozen_outpoints,
            &self.state.pending_spent_outpoints,
            self.state.chain_tip,
            &out_lens,
            rate,
            sig_scheme,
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
        ensure_gap_addresses(&self.account_deriver, &mut next)?;

        let mut new_utxos: Vec<SpendableUtxo> = Vec::new();
        let mut seen_outpoints: HashSet<String> = HashSet::new();
        let mut tx_heights: BTreeMap<String, i64> = BTreeMap::new();
        let mut tx_fees: BTreeMap<String, u64> = BTreeMap::new();
        let mut queried_addrs: HashSet<(BchChain, u32)> = HashSet::new();

        // Iteratively expand and scan BIP-44 gap addresses within this single `sync()` pass
        // (up to MAX_SYNC_GAP_ROUNDS = 20 rounds / 400 addresses), querying ONLY newly derived
        // addresses on each round so restored or busy wallets discover full gap chains cleanly.
        for _round in 0..MAX_SYNC_GAP_ROUNDS {
            let pending_addrs: Vec<DerivedBchAddress> = next
                .derived_addresses
                .iter()
                .filter(|a| queried_addrs.insert((a.chain, a.index)))
                .cloned()
                .collect();
            if pending_addrs.is_empty() {
                break;
            }
            let scripthashes: Vec<String> = pending_addrs
                .iter()
                .map(|a| a.scripthash.clone())
                .collect();
            // Query history BEFORE listunspent so a tx indexed between the two calls is already
            // reflected in `unspent_batches` (and below we also verify `seen_outpoints` consistency
            // directly to guard against out-of-order/sharded Fulcrum snapshots).
            let history_batches = client.batch_get_history(&scripthashes).await?;
            let unspent_batches = client.batch_list_unspent(&scripthashes).await?;

            let mut max_used_ext: Option<u32> = None;
            let mut max_used_chg: Option<u32> = None;

            for ((addr, utxo_rows), hist_rows) in pending_addrs
                .iter()
                .zip(unspent_batches)
                .zip(history_batches)
            {
                if !hist_rows.is_empty() || !utxo_rows.is_empty() {
                    match addr.chain {
                        BchChain::External => {
                            max_used_ext =
                                Some(max_used_ext.map_or(addr.index, |m| m.max(addr.index)));
                        }
                        BchChain::Change => {
                            max_used_chg =
                                Some(max_used_chg.map_or(addr.index, |m| m.max(addr.index)));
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
            let prev_recv = next.next_receive_index;
            let prev_chg = next.next_change_index;
            if let Some(m) = max_used_ext {
                next.next_receive_index = next.next_receive_index.max(m.saturating_add(1));
            }
            if let Some(m) = max_used_chg {
                next.next_change_index = next.next_change_index.max(m.saturating_add(1));
            }
            let prev_addr_count = next.derived_addresses.len();
            ensure_gap_addresses(&self.account_deriver, &mut next)?;
            if next.derived_addresses.len() == prev_addr_count
                && next.next_receive_index == prev_recv
                && next.next_change_index == prev_chg
            {
                break;
            }
        }

        let own_scripts: HashSet<Vec<u8>> = next
            .derived_addresses
            .iter()
            .filter_map(|a| hex::decode(&a.script_pubkey_hex).ok())
            .collect();

        // Fetch missing raw transactions in batches of 25 ordered strictly by RECENCY (unconfirmed
        // first, then highest block height descending — never lexicographical txid order!), PLUS
        // all uncached UTXO funding txs for defense-in-depth CashTokens 0xef & coinbase checks.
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
        if !needed_txids.is_empty()
            && let Ok(batch_results) = client.batch_get_raw_transactions(&needed_txids).await
        {
            for (txid, res) in needed_txids.into_iter().zip(batch_results) {
                if let Ok(parsed) = res {
                    next.tx_cache.insert(txid, parsed);
                }
            }
        }

        // Batch-fetch missing parent input txs for the 100 newest transactions strictly for inputs
        // belonging to this wallet (or non-P2PKH ambiguous inputs), skipping strangers' P2PKH
        // inputs via strict `scriptSig` push parsing so incoming txs don't waste RPC budget.
        let zero_txid = "00".repeat(32);
        let mut parent_needed: Vec<String> = Vec::new();
        let mut parent_seen: HashSet<String> = HashSet::new();
        for (txid, _) in recent_txs.iter().take(100) {
            if let Some(parsed) = next.tx_cache.get(*txid) {
                for inp in &parsed.inputs {
                    if inp.prev_txid == zero_txid || next.tx_cache.contains_key(&inp.prev_txid) {
                        continue;
                    }
                    if let Some(spk) = extract_p2pkh_script_pubkey_from_scriptsig(&inp.script_sig)
                        && !own_scripts.contains(spk.as_slice())
                    {
                        continue;
                    }
                    if parent_seen.insert(inp.prev_txid.clone()) {
                        parent_needed.push(inp.prev_txid.clone());
                        if parent_needed.len() >= MAX_OWN_PARENT_FETCHES_PER_SYNC {
                            break;
                        }
                    }
                }
            }
            if parent_needed.len() >= MAX_OWN_PARENT_FETCHES_PER_SYNC {
                break;
            }
        }
        if !parent_needed.is_empty()
            && let Ok(batch_results) = client.batch_get_raw_transactions(&parent_needed).await
        {
            for (prev_txid, res) in parent_needed.into_iter().zip(batch_results) {
                if let Ok(parsed) = res {
                    next.tx_cache.insert(prev_txid, parsed);
                }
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

        // Batch-fetch missing block headers for confirmed timestamps (bounded to 40 per sync).
        let mut needed_heights: BTreeSet<u64> = BTreeSet::new();
        for &h in tx_heights.values() {
            if h > 0 {
                let hu = h as u64;
                if !next.block_headers.contains_key(&hu) {
                    needed_heights.insert(hu);
                }
            }
        }
        let fetch_heights: Vec<u64> = needed_heights.into_iter().rev().take(40).collect();
        if !fetch_heights.is_empty()
            && let Ok(hdr_results) = client
                .batch_get_block_headers(next.network, &fetch_heights)
                .await
        {
            for (h, res) in fetch_heights.into_iter().zip(hdr_results) {
                if let Ok(hdr) = res {
                    next.block_headers.insert(h, hdr);
                }
            }
        }

        // Batch-check 0-conf DSProofs on unconfirmed transactions affecting our wallet.
        let unconf_txids: Vec<String> = tx_heights
            .iter()
            .filter(|(_, h)| **h <= 0)
            .map(|(txid, _)| txid.clone())
            .collect();
        let mut active_dsproofs = Vec::new();
        if !unconf_txids.is_empty()
            && let Ok(dsp_results) = client.batch_get_dsproofs(&unconf_txids).await
        {
            for res in dsp_results {
                if let Ok(Some(proof)) = res {
                    active_dsproofs.push(proof);
                }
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
        let mut history: Vec<BchHistoryEntry> = Vec::with_capacity(tx_heights.len());
        for (txid, raw_h) in &tx_heights {
            let confirmed = *raw_h > 0;
            let height = if confirmed { Some(*raw_h as u64) } else { None };
            let timestamp = height
                .and_then(|h| next.block_headers.get(&h))
                .map(|hdr| hdr.timestamp);
            let (net_delta_sats, computed_fee, amount_incomplete) =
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
                amount_incomplete,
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
        transport.sync_dsproof_subscriptions(self.unconfirmed_txids());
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
                let batch_addrs = self
                    .account_deriver
                    .derive_range(chain, cursor, HD_GAP_LIMIT)?;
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
        ensure_gap_addresses(&self.account_deriver, &mut self.state)?;
        self.sync(transport).await
    }

    /// Send exact `amount_sats` to `recipient_cashaddr` with optional 24-byte `OP_RETURN`,
    /// write-ahead spend locks, synthetic 0-conf change materialization, and 1x pre-mempool
    /// conflict retry (ECDSA default).
    pub async fn send<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        recipient_cashaddr: &str,
        amount_sats: u64,
        op_return_data: Option<&[u8]>,
        local_memo: Option<String>,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchSendResult> {
        self.send_with_scheme(
            transport,
            recipient_cashaddr,
            amount_sats,
            op_return_data,
            local_memo,
            fee_rate_override,
            BchSigScheme::Ecdsa,
        )
        .await
    }

    /// Send exact `amount_sats` to `recipient_cashaddr` with explicit [`BchSigScheme`].
    #[allow(clippy::too_many_arguments)]
    pub async fn send_with_scheme<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        recipient_cashaddr: &str,
        amount_sats: u64,
        op_return_data: Option<&[u8]>,
        local_memo: Option<String>,
        fee_rate_override: Option<u64>,
        sig_scheme: BchSigScheme,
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
                    sig_scheme,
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

    /// Sweep all spendable non-token UTXOs (`Send Max`) to `recipient_cashaddr` (ECDSA default).
    pub async fn send_max<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        recipient_cashaddr: &str,
        op_return_data: Option<&[u8]>,
        local_memo: Option<String>,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchSendResult> {
        self.send_max_with_scheme(
            transport,
            recipient_cashaddr,
            op_return_data,
            local_memo,
            fee_rate_override,
            BchSigScheme::Ecdsa,
        )
        .await
    }

    /// Sweep all spendable non-token UTXOs (`Send Max`) with explicit [`BchSigScheme`].
    pub async fn send_max_with_scheme<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        recipient_cashaddr: &str,
        op_return_data: Option<&[u8]>,
        local_memo: Option<String>,
        fee_rate_override: Option<u64>,
        sig_scheme: BchSigScheme,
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
                    sig_scheme,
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

    /// Consolidate up to 100 smallest spendable UTXOs into one clean HD change output (ECDSA default).
    pub async fn consolidate_utxos<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchSendResult> {
        self.consolidate_utxos_with_scheme(transport, fee_rate_override, BchSigScheme::Ecdsa)
            .await
    }

    /// Consolidate up to 100 smallest spendable UTXOs with explicit [`BchSigScheme`].
    pub async fn consolidate_utxos_with_scheme<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        fee_rate_override: Option<u64>,
        sig_scheme: BchSigScheme,
    ) -> BchResult<BchSendResult> {
        let rate = fee_rate_override
            .unwrap_or(self.state.fee_rate_sat_per_byte)
            .clamp(DEFAULT_MIN_FEE_PER_BYTE, MAX_SAFE_FEE_PER_BYTE);
        let sel = select_coins_for_consolidation_with_scheme(
            &self.state.utxos,
            &self.state.frozen_outpoints,
            &self.state.pending_spent_outpoints,
            self.state.chain_tip,
            rate,
            sig_scheme,
        )?;
        let change_idx = self.state.next_change_index;
        let dest = self
            .account_deriver
            .derive_address(BchChain::Change, change_idx)?;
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
            sig_scheme,
        )
        .await
    }

    /// Send to multiple BCH recipients in a single transaction (ECDSA default).
    pub async fn send_many<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        recipients: &[BchOutputRecipient],
        op_return_data: Option<&[u8]>,
        local_memo: Option<String>,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchSendResult> {
        self.send_many_with_scheme(
            transport,
            recipients,
            op_return_data,
            local_memo,
            fee_rate_override,
            BchSigScheme::Ecdsa,
        )
        .await
    }

    /// Send to multiple BCH recipients in a single transaction with explicit [`BchSigScheme`].
    pub async fn send_many_with_scheme<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        recipients: &[BchOutputRecipient],
        op_return_data: Option<&[u8]>,
        local_memo: Option<String>,
        fee_rate_override: Option<u64>,
        sig_scheme: BchSigScheme,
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
                    sig_scheme,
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
        sig_scheme: BchSigScheme,
    ) -> BchResult<BchSendResult> {
        let mut decoded_outputs: Vec<(String, Vec<u8>, u64)> =
            Vec::with_capacity(recipients.len());
        let mut recipient_specs: Vec<(u64, usize)> = Vec::with_capacity(recipients.len());

        for r in recipients {
            let dec = parse_cashaddr_with_default_network(
                &r.cashaddr,
                self.state.network.cashaddr_network(),
            )
            .map_err(|e| BchError::InvalidAddress(e.to_string()))?;
            let dust_floor = dec.dust_floor_sats();
            if r.amount_sats < dust_floor {
                return Err(BchError::DustOutput {
                    amount: r.amount_sats,
                    dust_floor,
                });
            }
            let script = dec.script_pubkey();
            recipient_specs.push((r.amount_sats, script.len()));
            decoded_outputs.push((dec.encode(), script, r.amount_sats));
        }

        let op_script = match op_return_data {
            Some(data) => Some(encode_op_return_script(data)?),
            None => None,
        };

        let rate = fee_rate_override
            .unwrap_or(self.state.fee_rate_sat_per_byte)
            .clamp(DEFAULT_MIN_FEE_PER_BYTE, MAX_SAFE_FEE_PER_BYTE);

        let sel = select_coins_many_with_scheme(
            &self.state.utxos,
            &self.state.frozen_outpoints,
            &self.state.pending_spent_outpoints,
            self.state.chain_tip,
            &recipient_specs,
            op_script.as_ref().map(Vec::len),
            rate,
            sig_scheme,
        )?;

        let change_dest = if sel.change_sats >= BCH_DUST_FLOOR_SATS {
            Some(
                self.account_deriver
                    .derive_address(BchChain::Change, self.state.next_change_index)?,
            )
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
            sig_scheme,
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
        let rebroadcast_meta = if let Some(pend) = self.state.pending_outgoing.get_mut(&norm) {
            pend.status = PendingTxStatus::BroadcastAccepted;
            pend.missing_sync_count = 0;
            Some((
                pend.is_sweep,
                pend.synthetic_change.clone(),
                pend.local_memo.clone(),
            ))
        } else {
            None
        };
        if let Some((is_sweep, synth_opt, memo)) = rebroadcast_meta {
            if let Some(synth) = synth_opt {
                if !self
                    .state
                    .utxos
                    .iter()
                    .any(|u| u.outpoint_key() == synth.outpoint_key())
                {
                    self.state.utxos.push(synth.clone());
                }
                if is_sweep {
                    self.state
                        .pending_sweeps
                        .insert(norm.clone(), (synth, 0));
                }
            }
            if let Some(memo_str) = memo
                && !memo_str.trim().is_empty()
            {
                self.state
                    .tx_memos
                    .entry(norm.clone())
                    .or_insert_with(|| memo_str.trim().to_string());
            }
        }
        self.persist().await?;
        transport.sync_dsproof_subscriptions(self.unconfirmed_txids());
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
                let promoted_meta =
                    if let Some(entry) = self.state.pending_outgoing.get_mut(&norm) {
                        entry.status = PendingTxStatus::BroadcastAccepted;
                        entry.missing_sync_count = 0;
                        Some((entry.is_sweep, entry.synthetic_change.clone()))
                    } else {
                        None
                    };
                if let Some((is_sweep, Some(synth))) = promoted_meta {
                    if !self
                        .state
                        .utxos
                        .iter()
                        .any(|u| u.outpoint_key() == synth.outpoint_key())
                    {
                        self.state.utxos.push(synth.clone());
                    }
                    if is_sweep {
                        self.state
                            .pending_sweeps
                            .insert(norm.clone(), (synth, 0));
                    }
                }
                self.persist().await?;
                transport.sync_dsproof_subscriptions(self.unconfirmed_txids());
                Ok(false)
            }
            Err(BchError::Electrum { ref message, .. }) if is_tx_not_found_message(message) => {
                // Server definitively reports tx unknown: safely release spend locks & synthetic UTXO.
                self.state.pending_outgoing.remove(&norm);
                self.state.pending_sweeps.remove(&norm);
                for op in &pend.spent_outpoints {
                    self.state.pending_spent_outpoints.remove(op);
                }
                self.state
                    .utxos
                    .retain(|u| !(u.synthetic_local && u.txid == norm));
                self.persist().await?;
                transport.sync_dsproof_subscriptions(self.unconfirmed_txids());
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
        sig_scheme: BchSigScheme,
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
            select_coins_send_max_with_scheme(
                &self.state.utxos,
                &self.state.frozen_outpoints,
                &self.state.pending_spent_outpoints,
                self.state.chain_tip,
                &out_lens,
                rate,
                sig_scheme,
            )?
        } else {
            select_coins_with_scheme(
                &self.state.utxos,
                &self.state.frozen_outpoints,
                &self.state.pending_spent_outpoints,
                self.state.chain_tip,
                amount_sats,
                &out_lens,
                rate,
                sig_scheme,
            )?
        };

        let change_dest = if sel.change_sats >= BCH_DUST_FLOOR_SATS {
            Some(
                self.account_deriver
                    .derive_address(BchChain::Change, self.state.next_change_index)?,
            )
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
            sig_scheme,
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
        sig_scheme: BchSigScheme,
    ) -> BchResult<BchSendResult> {
        // Verify Fulcrum handshake/checkpoint BEFORE signing or writing the WAL so a bad/mismatched
        // server never locks UTXOs, signs against stale state, or advances `next_change_index`.
        let client = FulcrumClient::new(transport);
        let handshake = client.ensure_handshake(self.state.network).await?;
        self.state.chain_tip = sanitize_chain_tip(
            handshake.tip_height,
            self.state.chain_tip,
            self.clock.now_secs(),
            self.state.network,
        );

        let mut signing_inputs = Vec::with_capacity(sel.selected.len());
        let mut spent_keys = Vec::with_capacity(sel.selected.len());
        for utxo in &sel.selected {
            let (sk, pk_bytes) = self
                .account_deriver
                .derive_signing_key(utxo.chain, utxo.hd_index)?;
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

        // Use `nLockTime = 0` (`nSequence = 0xffffffff`) so failover to a 1-block-lagging Fulcrum
        // server or minor reorg can never trigger `64: non-final` rejections.
        let signed = build_and_sign_p2pkh_tx_with_scheme(&signing_inputs, &outputs, 0, sig_scheme)?;
        if signed.size_bytes > sel.estimated_bytes {
            return Err(BchError::InvalidTx(format!(
                "signed transaction ({} bytes) exceeded conservative estimate ({} bytes)",
                signed.size_bytes, sel.estimated_bytes
            )));
        }
        validate_fee_ceiling(sel.fee_sats, sel.estimated_bytes.max(signed.size_bytes))?;
        let min_relay_fee = (signed.size_bytes as u64).saturating_mul(DEFAULT_MIN_FEE_PER_BYTE);
        if sel.fee_sats < min_relay_fee {
            return Err(BchError::InvalidTx(format!(
                "fee mismatch: computed fee {} sats < min relay {} sats for {} signed bytes",
                sel.fee_sats, min_relay_fee, signed.size_bytes
            )));
        }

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

        // True Write-Ahead Log (WAL): lock spent outpoints, record PendingTxStatus::BroadcastPending
        // with raw_tx_hex, advance change index, and persist BEFORE broadcasting!
        let prev_change_index = self.state.next_change_index;
        let bumped_change = change_dest.is_some();
        for key in &spent_keys {
            self.state.pending_spent_outpoints.insert(key.clone());
        }
        if bumped_change {
            self.state.next_change_index = self.state.next_change_index.saturating_add(1);
            ensure_gap_addresses(&self.account_deriver, &mut self.state)?;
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
                is_sweep: false,
                is_self_consolidation,
            },
        );
        self.persist().await?;

        match client.broadcast_transaction(&signed.raw_tx_hex).await {
            Ok(broadcast_txid) => {
                if !broadcast_txid.eq_ignore_ascii_case(&signed.txid) {
                    if let Some(wal) = self.state.pending_outgoing.get_mut(&signed.txid) {
                        wal.status = PendingTxStatus::Ambiguous;
                    }
                    self.persist().await?;
                    transport.sync_dsproof_subscriptions(self.unconfirmed_txids());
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
                transport.sync_dsproof_subscriptions(self.unconfirmed_txids());
                Ok(BchSendResult {
                    txid: auth_txid,
                    recipient_vout,
                    amount_sats: sel.send_amount_sats,
                    fee_sats: sel.fee_sats,
                    change_sats: sel.change_sats,
                    change_vout,
                    raw_tx_hex: signed.raw_tx_hex,
                    size_bytes: signed.size_bytes,
                    sweep_remainder: None,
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
                transport.sync_dsproof_subscriptions(self.unconfirmed_txids());
                Err(BchError::BroadcastAmbiguous(ambiguous.to_string()))
            }
        }
    }

    async fn execute_sweep_tx<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        spec: SweepTxSpec,
    ) -> BchResult<BchSendResult> {
        let client = FulcrumClient::new(transport);
        // Derive the destination receive address tentatively WITHOUT incrementing
        // `next_receive_index` or persisting state until all pre-broadcast checks & signing pass.
        let prev_receive_index = self.state.next_receive_index;
        let dest = find_or_derive(
            &self.account_deriver,
            &self.state,
            BchChain::External,
            prev_receive_index,
        )?;
        let dest_script = hex::decode(&dest.script_pubkey_hex)
            .map_err(|e| BchError::InvalidTx(format!("corrupt dest script hex: {e}")))?;

        let est_bytes = estimate_tx_bytes_with_scheme(
            spec.signing_inputs.len(),
            spec.uncompressed_inputs,
            spec.sig_scheme,
            &[dest_script.len()],
            false,
        );
        if est_bytes > MAX_STANDARD_BCH_TX_BYTES {
            return Err(BchError::InvalidTx(format!(
                "{} sweep transaction ({est_bytes} bytes) exceeds {MAX_STANDARD_BCH_TX_BYTES}-byte BCH standard relay limit",
                spec.context_label
            )));
        }
        let fee = (est_bytes as u64).saturating_mul(spec.rate);
        validate_fee_ceiling(fee, est_bytes)?;
        let sweep_amount = spec.total_sats.saturating_sub(fee);
        let dest_dust_floor = bch_dust_floor_for_script_len(dest_script.len());
        if sweep_amount < dest_dust_floor {
            if spec.sweep_remainder.skipped_cashtokens_utxos > 0 {
                return Err(BchError::CashTokensProtected(
                    "Spendable BCH on this key is below the dust floor after fees, and CashTokens UTXOs were quarantined to prevent token burn".into(),
                ));
            }
            if spec.sweep_remainder.skipped_immature_coinbase_utxos > 0 {
                return Err(BchError::InvalidTx(format!(
                    "Spendable BCH on this key is below the dust floor after fees, and immature coinbase UTXOs still require {MAINNET_COINBASE_MATURITY} confirmations"
                )));
            }
            if spec.sweep_remainder.remaining_clean_utxos > 0 {
                return Err(BchError::InvalidTx(format!(
                    "Selected {} sweep batch is uneconomical after fees while {} additional clean UTXO(s) remain unvisited",
                    spec.context_label,
                    spec.sweep_remainder.remaining_clean_utxos
                )));
            }
            if spec.rate > DEFAULT_MIN_FEE_PER_BYTE {
                return Err(BchError::InvalidTx(format!(
                    "Spendable BCH on this {} is uneconomical after fees at {} sat/byte; retry at {DEFAULT_MIN_FEE_PER_BYTE} sat/byte before treating as empty",
                    spec.context_label, spec.rate
                )));
            }
            return Err(BchError::DustOutput {
                amount: sweep_amount,
                dust_floor: dest_dust_floor,
            });
        }

        let signed = build_and_sign_p2pkh_tx_with_scheme(
            &spec.signing_inputs,
            &[TxOutputSpec {
                value_sats: sweep_amount,
                script_pubkey: dest_script,
            }],
            0,
            spec.sig_scheme,
        )?;
        if signed.size_bytes > est_bytes {
            return Err(BchError::InvalidTx(format!(
                "signed sweep transaction ({} bytes) exceeded conservative estimate ({} bytes)",
                signed.size_bytes, est_bytes
            )));
        }
        validate_fee_ceiling(fee, est_bytes.max(signed.size_bytes))?;
        let min_relay_fee = (signed.size_bytes as u64).saturating_mul(DEFAULT_MIN_FEE_PER_BYTE);
        if fee < min_relay_fee {
            return Err(BchError::InvalidTx(format!(
                "sweep fee mismatch: computed fee {fee} sats < min relay {min_relay_fee} sats for {} signed bytes",
                signed.size_bytes
            )));
        }

        let synth_utxo = SpendableUtxo {
            txid: signed.txid.clone(),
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

        // Atomic pre-broadcast WAL commit: provisionally reserve `next_receive_index` and record
        // the signed raw sweep tx (with empty `spent_outpoints` so external inputs never lock
        // wallet UTXOs) BEFORE broadcasting so `BroadcastAmbiguous` stays rebroadcastable.
        self.state.next_receive_index = prev_receive_index.saturating_add(1);
        ensure_gap_addresses(&self.account_deriver, &mut self.state)?;
        self.state.pending_outgoing.insert(
            signed.txid.clone(),
            PendingBroadcastBchTx {
                txid: signed.txid.clone(),
                amount_sats: sweep_amount,
                fee_sats: fee,
                recipient_address: dest.cashaddr,
                recipient_vout: 0,
                spent_outpoints: Vec::new(),
                synthetic_change: Some(synth_utxo.clone()),
                created_at_secs: self.clock.now_secs(),
                local_memo: Some(spec.local_memo.clone()),
                missing_sync_count: 0,
                status: PendingTxStatus::BroadcastPending,
                raw_tx_hex: Some(signed.raw_tx_hex.clone()),
                is_sweep: true,
                is_self_consolidation: false,
            },
        );
        self.persist().await?;

        match client.broadcast_transaction(&signed.raw_tx_hex).await {
            Ok(broadcast_txid) => {
                if !broadcast_txid.eq_ignore_ascii_case(&signed.txid) {
                    if let Some(wal) = self.state.pending_outgoing.get_mut(&signed.txid) {
                        wal.status = PendingTxStatus::Ambiguous;
                    }
                    self.state.chain_tip = spec.safe_tip;
                    self.persist().await?;
                    transport.sync_dsproof_subscriptions(self.unconfirmed_txids());
                    return Err(BchError::BroadcastAmbiguous(format!(
                        "Fulcrum server returned txid {broadcast_txid} != locally signed {}",
                        signed.txid
                    )));
                }
                let auth_txid = signed.txid.clone();
                if let Some(wal) = self.state.pending_outgoing.get_mut(&auth_txid) {
                    wal.status = PendingTxStatus::BroadcastAccepted;
                }
                self.state.chain_tip = spec.safe_tip;
                self.state.utxos.push(synth_utxo.clone());
                self.state
                    .pending_sweeps
                    .insert(auth_txid.clone(), (synth_utxo, 0));
                self.state
                    .tx_memos
                    .insert(auth_txid.clone(), spec.local_memo);
                self.persist().await?;
                transport.sync_dsproof_subscriptions(self.unconfirmed_txids());

                Ok(BchSendResult {
                    txid: auth_txid,
                    recipient_vout: 0,
                    amount_sats: sweep_amount,
                    fee_sats: fee,
                    change_sats: 0,
                    change_vout: None,
                    raw_tx_hex: signed.raw_tx_hex,
                    size_bytes: signed.size_bytes,
                    sweep_remainder: Some(spec.sweep_remainder),
                })
            }
            Err(BchError::BroadcastRejected { code, message }) => {
                // Definite pre-mempool rejection: remove WAL entry and roll back `next_receive_index`.
                self.state.pending_outgoing.remove(&signed.txid);
                if self.state.next_receive_index == prev_receive_index.saturating_add(1) {
                    self.state.next_receive_index = prev_receive_index;
                }
                self.persist().await?;
                Err(BchError::BroadcastRejected { code, message })
            }
            Err(ambiguous) => {
                // Ambiguous broadcast: preserve WAL entry as `Ambiguous` so the user can inspect
                // or rebroadcast the signed sweep transaction from the In-Flight UI.
                if let Some(wal) = self.state.pending_outgoing.get_mut(&signed.txid) {
                    wal.status = PendingTxStatus::Ambiguous;
                }
                self.state.chain_tip = spec.safe_tip;
                self.persist().await?;
                transport.sync_dsproof_subscriptions(self.unconfirmed_txids());
                Err(BchError::BroadcastAmbiguous(ambiguous.to_string()))
            }
        }
    }

    /// Sweep all clean (non-CashTokens) BCH UTXOs from a single WIF private key (`5`/`K`/`L`)
    /// into a fresh HD receive address of this wallet (ECDSA default).
    pub async fn sweep_wif<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        wif: &str,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchSendResult> {
        self.sweep_wif_with_scheme(transport, wif, fee_rate_override, BchSigScheme::Ecdsa)
            .await
    }

    /// Sweep all clean (non-CashTokens) BCH UTXOs from a single WIF private key with explicit
    /// [`BchSigScheme`].
    pub async fn sweep_wif_with_scheme<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        wif: &str,
        fee_rate_override: Option<u64>,
        sig_scheme: BchSigScheme,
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
        let per_input_fee =
            (sig_scheme.p2pkh_input_bytes(!decoded_wif.compressed) as u64).saturating_mul(rate);
        let min_per_input_fee = (sig_scheme.p2pkh_input_bytes(!decoded_wif.compressed) as u64)
            .saturating_mul(DEFAULT_MIN_FEE_PER_BYTE);

        let batches = client
            .batch_list_unspent(std::slice::from_ref(&decoded_wif.scripthash))
            .await?;
        let mut rows = batches.into_iter().next().unwrap_or_default();
        if rows.is_empty() {
            return Err(BchError::InsufficientFunds {
                available: 0,
                required: BCH_DUST_FLOOR_SATS,
            });
        }
        // Prioritize largest UTXOs first so 100 small UTXOs ahead of a large UTXO #101+
        // can never trigger a false DustOutput or starve recoverable BCH.
        rows.sort_by(|a, b| {
            b.value_sats
                .cmp(&a.value_sats)
                .then_with(|| a.txid.cmp(&b.txid))
                .then_with(|| a.vout.cmp(&b.vout))
        });

        // Batch-fetch raw transactions for candidate economical non-token UTXOs (chunks of 25),
        // any confirmed UTXO below coinbase maturity (< 100 confs, even on Fulcrum >= 1.5),
        // and on Fulcrum < 1.5 all non-token UTXOs so CashTokens outputs are never misclassified.
        let mut txids_to_fetch: Vec<String> = Vec::new();
        let mut seen_txids: HashSet<String> = HashSet::new();
        let mut candidate_count = 0usize;
        let mut any_potentially_immature_coinbase = false;
        for row in &rows {
            if row.has_token_data {
                continue;
            }
            let economical = row.value_sats > per_input_fee;
            let potentially_immature_coinbase =
                row.height > 0 && !is_coinbase_mature(row.height, safe_tip);
            if potentially_immature_coinbase {
                any_potentially_immature_coinbase = true;
            }
            if economical && candidate_count < MAX_CONSOLIDATION_INPUTS {
                if seen_txids.insert(row.txid.clone()) {
                    txids_to_fetch.push(row.txid.clone());
                }
                candidate_count += 1;
            } else if (!supports_v15_tokens || potentially_immature_coinbase)
                && seen_txids.insert(row.txid.clone())
            {
                txids_to_fetch.push(row.txid.clone());
            }
        }
        let mut prefetched_raw: HashMap<String, BchResult<ParsedRawTx>> = HashMap::new();
        if !txids_to_fetch.is_empty() {
            match client.batch_get_raw_transactions(&txids_to_fetch).await {
                Ok(results) => {
                    for (txid, res) in txids_to_fetch.into_iter().zip(results) {
                        prefetched_raw.insert(txid, res);
                    }
                }
                Err(e) if !supports_v15_tokens => {
                    return Err(BchError::CashTokensProtected(format!(
                        "Aborted WIF sweep: could not verify CashTokens status on Fulcrum < 1.5 ({e})"
                    )));
                }
                Err(e) if any_potentially_immature_coinbase => {
                    return Err(BchError::InvalidTx(format!(
                        "Aborted WIF sweep: could not verify coinbase maturity status ({e})"
                    )));
                }
                Err(_) => {}
            }
        }

        let mut signing_inputs = Vec::new();
        let mut total_sats = 0u64;
        let mut total_clean_utxos = 0usize;
        let mut skipped_tokens = 0usize;
        let mut skipped_immature_coinbase = 0usize;
        let mut skipped_uneconomical = 0usize;
        let mut max_uneconomical_sats = 0u64;
        let mut any_economical_at_min_rate = false;

        for row in rows {
            let mut has_tokens = row.has_token_data;
            let mut is_immature_coinbase = false;
            let economical = row.value_sats > per_input_fee;
            let potentially_immature_coinbase =
                row.height > 0 && !is_coinbase_mature(row.height, safe_tip);
            let need_raw_check = !has_tokens
                && (!supports_v15_tokens
                    || potentially_immature_coinbase
                    || (economical && signing_inputs.len() < MAX_CONSOLIDATION_INPUTS));
            if need_raw_check {
                if !prefetched_raw.contains_key(&row.txid) {
                    let fetched = client.get_raw_transaction(&row.txid).await;
                    prefetched_raw.insert(row.txid.clone(), fetched);
                }
                match prefetched_raw.get(&row.txid) {
                    Some(Ok(parsed)) => {
                        if let Some(out) = parsed.outputs.iter().find(|o| o.vout == row.vout)
                            && out.has_cashtokens
                        {
                            has_tokens = true;
                        }
                        if is_coinbase_tx(parsed) && !is_coinbase_mature(row.height, safe_tip) {
                            is_immature_coinbase = true;
                        }
                    }
                    Some(Err(e)) if !supports_v15_tokens => {
                        return Err(BchError::CashTokensProtected(format!(
                            "Aborted WIF sweep: could not verify CashTokens status of {} on Fulcrum < 1.5 ({e})",
                            row.txid
                        )));
                    }
                    Some(Err(e)) if potentially_immature_coinbase => {
                        return Err(BchError::InvalidTx(format!(
                            "Aborted WIF sweep: could not verify coinbase maturity status of {} ({e})",
                            row.txid
                        )));
                    }
                    _ => {}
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
            if !economical {
                skipped_uneconomical += 1;
                max_uneconomical_sats = max_uneconomical_sats.max(row.value_sats);
                if row.value_sats > min_per_input_fee {
                    any_economical_at_min_rate = true;
                    if rate > DEFAULT_MIN_FEE_PER_BYTE {
                        // Spendable at 1 sat/byte even if skipped at an elevated fee rate:
                        // count as remaining clean UTXO so callers never tombstone the backup!
                        total_clean_utxos += 1;
                    }
                }
                continue;
            }
            total_clean_utxos += 1;
            if signing_inputs.len() >= MAX_CONSOLIDATION_INPUTS {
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
        let sweep_remainder = BchSweepRemainder {
            remaining_clean_utxos: total_clean_utxos.saturating_sub(signing_inputs.len()),
            skipped_cashtokens_utxos: skipped_tokens,
            skipped_immature_coinbase_utxos: skipped_immature_coinbase,
            skipped_uneconomical_utxos: skipped_uneconomical,
        };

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
            if skipped_uneconomical > 0 {
                if rate > DEFAULT_MIN_FEE_PER_BYTE {
                    return Err(BchError::InvalidTx(format!(
                        "WIF sweep uneconomical at current fee rate ({rate} sat/byte; {skipped_uneconomical} UTXO(s) skipped{}): retry at {DEFAULT_MIN_FEE_PER_BYTE} sat/byte before treating key as empty",
                        if any_economical_at_min_rate {
                            ", including UTXO(s) spendable at 1 sat/byte"
                        } else {
                            ""
                        }
                    )));
                }
                return Err(BchError::DustOutput {
                    amount: max_uneconomical_sats,
                    dust_floor: BCH_DUST_FLOOR_SATS,
                });
            }
            return Err(BchError::InsufficientFunds {
                available: 0,
                required: BCH_DUST_FLOOR_SATS,
            });
        }

        self.execute_sweep_tx(
            transport,
            SweepTxSpec {
                signing_inputs,
                total_sats,
                uncompressed_inputs: !decoded_wif.compressed,
                sig_scheme,
                rate,
                safe_tip,
                context_label: "WIF",
                local_memo: format!("Swept WIF {}", decoded_wif.cashaddr),
                sweep_remainder,
            },
        )
        .await
    }

    /// Sweep all clean (non-CashTokens) BCH UTXOs from an external 12/24-word BIP-39 phrase
    /// (supporting BOTH `m/44'/145'/0'` AND legacy `m/44'/0'/0'`) into this wallet's HD address
    /// (ECDSA default).
    pub async fn sweep_external_mnemonic<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        external_mnemonic: &str,
        scheme: BchDerivationScheme,
        fee_rate_override: Option<u64>,
    ) -> BchResult<BchSendResult> {
        self.sweep_external_mnemonic_with_scheme(
            transport,
            external_mnemonic,
            scheme,
            fee_rate_override,
            BchSigScheme::Ecdsa,
        )
        .await
    }

    /// Sweep all clean (non-CashTokens) BCH UTXOs from an external 12/24-word BIP-39 phrase
    /// with explicit [`BchSigScheme`].
    pub async fn sweep_external_mnemonic_with_scheme<T: BchFulcrumTransport>(
        &mut self,
        transport: &T,
        external_mnemonic: &str,
        scheme: BchDerivationScheme,
        fee_rate_override: Option<u64>,
        sig_scheme: BchSigScheme,
    ) -> BchResult<BchSendResult> {
        let ext_seed = mnemonic_to_seed(external_mnemonic)?;
        let ext_deriver = BchAccountDeriver::from_seed(&ext_seed, self.state.network, scheme)?;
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
        let per_input_fee = (sig_scheme.p2pkh_input_bytes(false) as u64).saturating_mul(rate);
        let min_per_input_fee =
            (sig_scheme.p2pkh_input_bytes(false) as u64).saturating_mul(DEFAULT_MIN_FEE_PER_BYTE);

        let mut discovered: Vec<(DerivedBchAddress, crate::fulcrum::FulcrumUtxoRow)> = Vec::new();
        for chain in [BchChain::External, BchChain::Change] {
            let mut cursor: u32 = 0;
            loop {
                let addrs = ext_deriver.derive_range(chain, cursor, HD_GAP_LIMIT)?;
                let shs: Vec<String> = addrs.iter().map(|a| a.scripthash.clone()).collect();
                let hists = client.batch_get_history(&shs).await?;
                let unspents = client.batch_list_unspent(&shs).await?;
                let mut used_in_window = false;

                for ((addr, hist), urows) in addrs.into_iter().zip(hists.iter()).zip(unspents) {
                    if !hist.is_empty() || !urows.is_empty() {
                        used_in_window = true;
                    }
                    for row in urows {
                        discovered.push((addr.clone(), row));
                    }
                }
                cursor += HD_GAP_LIMIT;
                if !used_in_window || cursor >= 400 {
                    break;
                }
            }
        }
        if discovered.is_empty() {
            return Err(BchError::InsufficientFunds {
                available: 0,
                required: BCH_DUST_FLOOR_SATS,
            });
        }

        // Prioritize largest spendable UTXOs first across both External and Change chains so
        // 100 small UTXOs can never starve larger UTXOs past `MAX_CONSOLIDATION_INPUTS`.
        discovered.sort_by(|(addr_a, a), (addr_b, b)| {
            b.value_sats
                .cmp(&a.value_sats)
                .then_with(|| addr_a.chain.cmp(&addr_b.chain))
                .then_with(|| addr_a.index.cmp(&addr_b.index))
                .then_with(|| a.txid.cmp(&b.txid))
                .then_with(|| a.vout.cmp(&b.vout))
        });

        let mut txids_to_fetch: Vec<String> = Vec::new();
        let mut seen_txids: HashSet<String> = HashSet::new();
        let mut candidate_count = 0usize;
        let mut any_potentially_immature_coinbase = false;
        for (_, row) in &discovered {
            if row.has_token_data {
                continue;
            }
            let economical = row.value_sats > per_input_fee;
            let potentially_immature_coinbase =
                row.height > 0 && !is_coinbase_mature(row.height, safe_tip);
            if potentially_immature_coinbase {
                any_potentially_immature_coinbase = true;
            }
            if economical && candidate_count < MAX_CONSOLIDATION_INPUTS {
                if seen_txids.insert(row.txid.clone()) {
                    txids_to_fetch.push(row.txid.clone());
                }
                candidate_count += 1;
            } else if (!supports_v15_tokens || potentially_immature_coinbase)
                && seen_txids.insert(row.txid.clone())
            {
                txids_to_fetch.push(row.txid.clone());
            }
        }
        let mut prefetched_raw: HashMap<String, BchResult<ParsedRawTx>> = HashMap::new();
        if !txids_to_fetch.is_empty() {
            match client.batch_get_raw_transactions(&txids_to_fetch).await {
                Ok(results) => {
                    for (txid, res) in txids_to_fetch.into_iter().zip(results) {
                        prefetched_raw.insert(txid, res);
                    }
                }
                Err(e) if !supports_v15_tokens => {
                    return Err(BchError::CashTokensProtected(format!(
                        "Aborted mnemonic sweep: could not verify CashTokens status on Fulcrum < 1.5 ({e})"
                    )));
                }
                Err(e) if any_potentially_immature_coinbase => {
                    return Err(BchError::InvalidTx(format!(
                        "Aborted mnemonic sweep: could not verify coinbase maturity status ({e})"
                    )));
                }
                Err(_) => {}
            }
        }

        let mut signing_inputs = Vec::new();
        let mut total_sats = 0u64;
        let mut total_clean_utxos = 0usize;
        let mut skipped_tokens = 0usize;
        let mut skipped_immature_coinbase = 0usize;
        let mut skipped_uneconomical = 0usize;
        let mut max_uneconomical_sats = 0u64;
        let mut any_economical_at_min_rate = false;

        for (addr, row) in discovered {
            let mut has_tokens = row.has_token_data;
            let mut is_immature_coinbase = false;
            let economical = row.value_sats > per_input_fee;
            let potentially_immature_coinbase =
                row.height > 0 && !is_coinbase_mature(row.height, safe_tip);
            let need_raw_check = !has_tokens
                && (!supports_v15_tokens
                    || potentially_immature_coinbase
                    || (economical && signing_inputs.len() < MAX_CONSOLIDATION_INPUTS));
            if need_raw_check {
                if !prefetched_raw.contains_key(&row.txid) {
                    let fetched = client.get_raw_transaction(&row.txid).await;
                    prefetched_raw.insert(row.txid.clone(), fetched);
                }
                match prefetched_raw.get(&row.txid) {
                    Some(Ok(parsed)) => {
                        if let Some(out) = parsed.outputs.iter().find(|o| o.vout == row.vout)
                            && out.has_cashtokens
                        {
                            has_tokens = true;
                        }
                        if is_coinbase_tx(parsed) && !is_coinbase_mature(row.height, safe_tip) {
                            is_immature_coinbase = true;
                        }
                    }
                    Some(Err(e)) if !supports_v15_tokens => {
                        return Err(BchError::CashTokensProtected(format!(
                            "Aborted mnemonic sweep: could not verify CashTokens status of {} on Fulcrum < 1.5 ({e})",
                            row.txid
                        )));
                    }
                    Some(Err(e)) if potentially_immature_coinbase => {
                        return Err(BchError::InvalidTx(format!(
                            "Aborted mnemonic sweep: could not verify coinbase maturity status of {} ({e})",
                            row.txid
                        )));
                    }
                    _ => {}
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
            if !economical {
                skipped_uneconomical += 1;
                max_uneconomical_sats = max_uneconomical_sats.max(row.value_sats);
                if row.value_sats > min_per_input_fee {
                    any_economical_at_min_rate = true;
                    if rate > DEFAULT_MIN_FEE_PER_BYTE {
                        total_clean_utxos += 1;
                    }
                }
                continue;
            }
            total_clean_utxos += 1;
            if signing_inputs.len() >= MAX_CONSOLIDATION_INPUTS {
                continue;
            }
            let (sk, pk_bytes) = ext_deriver.derive_signing_key(addr.chain, addr.index)?;
            total_sats = total_sats
                .checked_add(row.value_sats)
                .ok_or_else(|| BchError::InvalidTx("sweep UTXO value sum overflow".into()))?;
            signing_inputs.push(SigningInputSpec {
                prev_txid: row.txid,
                prev_vout: row.vout,
                value_sats: row.value_sats,
                prev_script_pubkey: hex::decode(&addr.script_pubkey_hex).expect("valid script hex"),
                secret_key: Zeroizing::new(*sk),
                pubkey_bytes: pk_bytes,
            });
        }
        let sweep_remainder = BchSweepRemainder {
            remaining_clean_utxos: total_clean_utxos.saturating_sub(signing_inputs.len()),
            skipped_cashtokens_utxos: skipped_tokens,
            skipped_immature_coinbase_utxos: skipped_immature_coinbase,
            skipped_uneconomical_utxos: skipped_uneconomical,
        };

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
            if skipped_uneconomical > 0 {
                if rate > DEFAULT_MIN_FEE_PER_BYTE {
                    return Err(BchError::InvalidTx(format!(
                        "Mnemonic sweep uneconomical at current fee rate ({rate} sat/byte; {skipped_uneconomical} UTXO(s) skipped{}): retry at {DEFAULT_MIN_FEE_PER_BYTE} sat/byte before treating phrase as empty",
                        if any_economical_at_min_rate {
                            ", including UTXO(s) spendable at 1 sat/byte"
                        } else {
                            ""
                        }
                    )));
                }
                return Err(BchError::DustOutput {
                    amount: max_uneconomical_sats,
                    dust_floor: BCH_DUST_FLOOR_SATS,
                });
            }
            return Err(BchError::InsufficientFunds {
                available: 0,
                required: BCH_DUST_FLOOR_SATS,
            });
        }

        self.execute_sweep_tx(
            transport,
            SweepTxSpec {
                signing_inputs,
                total_sats,
                uncompressed_inputs: false,
                sig_scheme,
                rate,
                safe_tip,
                context_label: "mnemonic",
                local_memo: "Swept external BCH recovery phrase".into(),
                sweep_remainder,
            },
        )
        .await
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
    verify_payment_to_address_with_vout(
        transport,
        network,
        txid,
        expected_addresses,
        min_sats,
        None,
        require_spv_if_confirmed,
    )
    .await
}

/// Standalone trust-minimized on-chain BCH payment verifier backed by [`BchHeaderChain`].
///
/// When `header_chain` is initialized and covers the confirmed block height `h` (directly in the
/// forward ASERT header chain for `h >= cp_height`, within 4 fast catch-up batches, or via 1-RPC
/// Electrum 1.4 `cp_height` Merkle proof for `h < cp_height`):
/// - `block_time` and `confirmations` derive strictly from verified PoW headers (never unverified
///   `handshake.tip_height` or self-declared `nBits`).
/// - SPV Merkle inclusion verifies directly against the header-chain Merkle root with zero extra
///   cross-check WebSocket connections.
///
/// While the background header chain is still catching up (e.g. first sync on a custom server),
/// falls back cleanly to Wave 0's mainnet PoW difficulty floor + dual-server SPV header cross-check.
#[allow(clippy::too_many_arguments)]
pub async fn verify_payment_to_address_with_headers<T, H, C>(
    transport: &T,
    header_chain: &mut BchHeaderChain<H>,
    clock: &C,
    network: BchNetwork,
    txid: &str,
    expected_addresses: &[String],
    min_sats: u64,
    expected_vout: Option<u32>,
    require_spv_if_confirmed: bool,
) -> BchResult<BchPaymentVerification>
where
    T: BchFulcrumTransport,
    H: BchHeaderStorage,
    C: BchClock,
{
    verify_payment_core(
        transport,
        Some((header_chain, clock)),
        network,
        txid,
        expected_addresses,
        min_sats,
        expected_vout,
        require_spv_if_confirmed,
    )
    .await
}

/// Standalone trust-minimized on-chain BCH payment verifier with optional exact `expected_vout`
/// pinning (Wave 0 dual-server SPV path without local header chain).
pub async fn verify_payment_to_address_with_vout<T: BchFulcrumTransport>(
    transport: &T,
    network: BchNetwork,
    txid: &str,
    expected_addresses: &[String],
    min_sats: u64,
    expected_vout: Option<u32>,
    require_spv_if_confirmed: bool,
) -> BchResult<BchPaymentVerification> {
    struct NoopHeaderStorage;
    #[async_trait::async_trait(?Send)]
    impl BchHeaderStorage for NoopHeaderStorage {
        async fn load_bytes(&self, _key: &str) -> BchResult<Option<Vec<u8>>> {
            Ok(None)
        }
        async fn save_bytes(&self, _key: &str, _data: &[u8]) -> BchResult<()> {
            Ok(())
        }
        async fn delete_bytes(&self, _key: &str) -> BchResult<()> {
            Ok(())
        }
        async fn clear_prefix(&self, _prefix: &str) -> BchResult<()> {
            Ok(())
        }
    }
    struct ZeroClock;
    impl BchClock for ZeroClock {
        fn now_secs(&self) -> u64 {
            0
        }
    }

    verify_payment_core::<T, NoopHeaderStorage, ZeroClock>(
        transport,
        None,
        network,
        txid,
        expected_addresses,
        min_sats,
        expected_vout,
        require_spv_if_confirmed,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn verify_payment_core<T, H, C>(
    transport: &T,
    header_ctx: Option<(&mut BchHeaderChain<H>, &C)>,
    network: BchNetwork,
    txid: &str,
    expected_addresses: &[String],
    min_sats: u64,
    expected_vout: Option<u32>,
    require_spv_if_confirmed: bool,
) -> BchResult<BchPaymentVerification>
where
    T: BchFulcrumTransport,
    H: BchHeaderStorage,
    C: BchClock,
{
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
    let mut matched_outputs: Vec<(u32, u64)> = Vec::new();
    let mut paid_sats: u64 = 0;
    let mut matched_scripthash: Option<String> = None;
    let mut op_return_data: Option<Vec<u8>> = None;

    for out in &parsed.outputs {
        if let Some(ref data) = out.op_return_data
            && (data.starts_with(b"NBT1") || op_return_data.is_none())
        {
            op_return_data = Some(data.clone());
        }
        if let Some(req_vout) = expected_vout
            && out.vout != req_vout
        {
            continue;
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
            matched_outputs.push((out.vout, out.value_sats));
            paid_sats = paid_sats.saturating_add(out.value_sats);
        }
    }

    let Some(matched_vout) = best_vout else {
        if let Some(req_vout) = expected_vout {
            return Err(BchError::InvalidTx(format!(
                "transaction output vout {req_vout} does not pay any expected recipient CashAddr"
            )));
        }
        return Err(BchError::InvalidTx(
            "transaction does not pay any expected recipient CashAddr".into(),
        ));
    };
    if paid_sats < min_sats {
        return Err(BchError::InvalidTx(format!(
            "verified on-chain output ({paid_sats} sats) is below minimum ({min_sats} sats)"
        )));
    }

    // Check confirmation height via recipient scripthash history (fail closed — never swallow
    // history errors or missing rows into 0-conf, which would allow historical tx replay on
    // high-volume static CashAddrs!).
    let mut block_height: Option<u64> = None;
    let mut verified_header: Option<BlockHeaderInfo> = None;
    let sh = matched_scripthash.ok_or_else(|| {
        BchError::InvalidTx("missing matched recipient scripthash".into())
    })?;
    match client.batch_get_history(&[sh]).await {
        Ok(mut hists) => {
            let rows = hists.pop().ok_or_else(|| {
                BchError::InvalidTx("empty batch_get_history response".into())
            })?;
            let row = rows
                .into_iter()
                .find(|r| r.txid == norm_txid)
                .ok_or_else(|| {
                    BchError::InvalidTx(
                        "transaction not found in recipient scripthash history".into(),
                    )
                })?;
            if row.height > 0 {
                block_height = Some(row.height as u64);
            }
        }
        Err(hist_err) => {
            // Tier 1 fallback (e.g. "history too large" on popular donation addresses):
            // Electrum Cash 1.4.5+ `blockchain.transaction.get_height(txid)`.
            match client.get_transaction_height(&norm_txid).await {
                Ok(Some(0)) => {
                    block_height = None;
                }
                Ok(Some(h)) => {
                    block_height = Some(h);
                }
                Ok(None) => {
                    return Err(BchError::InvalidTx(
                        "transaction height unknown on Fulcrum (not in mempool or chain)".into(),
                    ));
                }
                Err(ref height_err) if is_electrum_method_not_found(height_err) => {
                    // Tier 2 fallback (only when server lacks `get_height`):
                    // `blockchain.transaction.get(txid, true)` validated against block header hash
                    // (probing `h + 1` once against tip race).
                    let verbose = client
                        .get_transaction_verbose(&norm_txid)
                        .await
                        .map_err(|verb_err| {
                            BchError::InvalidTx(format!(
                                "failed to determine tx confirmation status (history: {hist_err}; verbose fallback: {verb_err})"
                            ))
                        })?;
                    match (verbose.confirmations, verbose.blockhash) {
                        (Some(confs), Some(bh)) if confs > 0 => {
                            let base_h = handshake
                                .tip_height
                                .saturating_sub(confs.saturating_sub(1));
                            let mut matched_hdr = None;
                            for cand_h in [base_h, base_h.saturating_add(1)] {
                                if cand_h == 0 {
                                    continue;
                                }
                                if let Ok(hdr) = client.get_block_header(network, cand_h).await
                                    && hdr.block_hash.eq_ignore_ascii_case(&bh)
                                {
                                    matched_hdr = Some((cand_h, hdr));
                                    break;
                                }
                            }
                            let Some((resolved_h, hdr)) = matched_hdr else {
                                return Err(BchError::InvalidTx(format!(
                                    "verbose tx blockhash {bh} did not match Fulcrum block header at height {base_h} or {}",
                                    base_h.saturating_add(1)
                                )));
                            };
                            block_height = Some(resolved_h);
                            verified_header = Some(hdr);
                        }
                        (None | Some(0), None) => {
                            block_height = None;
                        }
                        _ => {
                            return Err(BchError::InvalidTx(
                                "inconsistent verbose transaction confirmation metadata".into(),
                            ));
                        }
                    }
                }
                Err(height_err) => {
                    return Err(BchError::InvalidTx(format!(
                        "failed to determine tx confirmation status (history: {hist_err}; get_height: {height_err})"
                    )));
                }
            }
        }
    }

    let confirmed = block_height.is_some();
    let mut confirmations = match block_height {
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

    // Fetch block header timestamp (for anti-replay min_timestamp checks), preferring the
    // verified forward ASERT header chain / `cp_height` Merkle proof when available and falling
    // back cleanly to Wave 0 mainnet PoW floor + dual-server SPV cross-check while catching up.
    let mut block_time: Option<u64> = None;
    let mut spv_merkle_verified = false;
    if let Some(h) = block_height {
        // Attempt authoritative resolution from `BchHeaderChain` if anchored & caught up
        // (or within 4 fast catch-up batches, or historical `h < cp_height` with Merkle root).
        let mut chain_verified_hdr: Option<BlockHeaderInfo> = None;
        if let Some((chain, clock)) = header_ctx
            && chain.is_initialized()
        {
            let cp_h = chain.checkpoint_height();
            let tip_h = chain.tip_height();
            let can_resolve_fast = (h >= cp_h && h <= tip_h.saturating_add(HEADER_CHUNK_LEN * 4))
                || (h < cp_h && chain.checkpoint().and_then(|c| c.header_merkle_root.as_ref()).is_some());
            if can_resolve_fast {
                match chain.resolve_verified_header(&client, h, clock, Some(4)).await {
                    Ok(hdr) => {
                        let verified_tip = chain.tip_height().max(cp_h);
                        confirmations = if verified_tip >= h {
                            u32::try_from(verified_tip.saturating_sub(h).saturating_add(1))
                                .unwrap_or(u32::MAX)
                        } else {
                            1
                        };
                        chain_verified_hdr = Some(hdr);
                    }
                    Err(BchError::CheckpointMismatch(msg)) => {
                        return Err(BchError::CheckpointMismatch(msg));
                    }
                    Err(_) => {}
                }
            }
        }

        if let Some(hdr) = chain_verified_hdr {
            block_time = Some(hdr.timestamp);
            if require_spv_if_confirmed {
                let proof = client.get_merkle_proof(&norm_txid, h).await?;
                let merkle_ok =
                    verify_spv_merkle_inclusion(&norm_txid, &proof, &hdr.merkle_root_le_hex)?;
                if !merkle_ok {
                    return Err(BchError::InvalidTx(
                        "SPV Merkle inclusion proof verification failed".into(),
                    ));
                }
                spv_merkle_verified = true;
            }
        } else {
            if network == BchNetwork::Mainnet && h < BCH_CHECKPOINT_HEIGHT {
                return Err(BchError::InvalidTx(format!(
                    "confirmed block height {h} predates BCH mainnet checkpoint ({BCH_CHECKPOINT_HEIGHT})"
                )));
            }
            let hdr = match verified_header {
                Some(h_info) => h_info,
                None => client.get_block_header(network, h).await?,
            };
            block_time = Some(hdr.timestamp);
            if require_spv_if_confirmed {
                let proof = client.get_merkle_proof(&norm_txid, h).await?;
                let merkle_ok =
                    verify_spv_merkle_inclusion(&norm_txid, &proof, &hdr.merkle_root_le_hex)?;
                if !merkle_ok {
                    return Err(BchError::InvalidTx(
                        "SPV Merkle inclusion proof verification failed".into(),
                    ));
                }
                let corroborated = transport
                    .cross_check_block_header(h, &hdr.block_hash)
                    .await?;
                if !corroborated {
                    return Err(BchError::InvalidTx(format!(
                        "SPV header cross-check mismatch at height {h}: independent Fulcrum servers disagree on block hash {}",
                        hdr.block_hash
                    )));
                }
                spv_merkle_verified = true;
            }
        }
    }

    Ok(BchPaymentVerification {
        txid: norm_txid,
        matched_vout,
        matched_outputs,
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

/// Validate an untrusted `chain_tip` height from a Fulcrum server against a tight plausibility
/// ceiling (`792_772 + (elapsed / 600) + (elapsed / 6_000) + 1_000`) and strictly below Bitcoin's
/// `500_000_000` Unix-timestamp locktime threshold.
///
/// Intentionally does NOT latch monotonically upward (`candidate.max(safe_current)`), so switching
/// away from a rogue server immediately heals `chain_tip` downward to the active honest server's
/// verified tip height.
fn sanitize_chain_tip(candidate: u64, current: u64, now_secs: u64, network: BchNetwork) -> u64 {
    let max_plausible = max_plausible_chain_tip(now_secs, network);
    if network != BchNetwork::Mainnet {
        let safe_current = current.min(max_plausible);
        return if candidate > 0 && candidate <= max_plausible {
            candidate
        } else {
            safe_current
        };
    }
    let safe_current = if current >= BCH_CHECKPOINT_HEIGHT && current <= max_plausible {
        current
    } else {
        BCH_CHECKPOINT_HEIGHT
    };
    if candidate >= BCH_CHECKPOINT_HEIGHT && candidate <= max_plausible {
        candidate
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

fn ensure_gap_addresses(
    deriver: &BchAccountDeriver,
    state: &mut BchWalletState,
) -> BchResult<()> {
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
            e.insert(deriver.derive_address(BchChain::External, idx)?);
        }
    }
    for idx in 0..chg_end {
        if let std::collections::hash_map::Entry::Vacant(e) =
            existing.entry((BchChain::Change, idx))
        {
            e.insert(deriver.derive_address(BchChain::Change, idx)?);
        }
    }

    let mut list: Vec<DerivedBchAddress> = existing.into_values().collect();
    list.sort_by(|a, b| a.chain.cmp(&b.chain).then_with(|| a.index.cmp(&b.index)));
    state.derived_addresses = list;
    Ok(())
}

fn find_or_derive(
    deriver: &BchAccountDeriver,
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
    deriver.derive_address(chain, index)
}

fn compute_tx_net_delta(
    txid: &str,
    tx_cache: &BTreeMap<String, ParsedRawTx>,
    own_scripts: &HashSet<Vec<u8>>,
) -> (i64, Option<u64>, bool) {
    let Some(tx) = tx_cache.get(txid) else {
        return (0, None, true);
    };
    let mut outputs_to_us: u64 = 0;
    let mut total_outputs: u64 = 0;
    for out in &tx.outputs {
        total_outputs = total_outputs.saturating_add(out.value_sats);
        let base_script = strip_cashtokens_prefix(&out.script_pubkey);
        if own_scripts.contains(base_script) {
            outputs_to_us = outputs_to_us.saturating_add(out.value_sats);
        }
    }

    let zero_txid = "00".repeat(32);
    let mut inputs_from_us: u64 = 0;
    let mut total_inputs: u64 = 0;
    let mut all_inputs_known = !tx.inputs.is_empty();
    let mut all_own_inputs_known = true;
    for inp in &tx.inputs {
        if inp.prev_txid == zero_txid && inp.prev_vout == u32::MAX {
            all_inputs_known = false;
            continue;
        }
        if let Some(prev) = tx_cache.get(&inp.prev_txid)
            && let Some(prev_out) = prev.outputs.iter().find(|o| o.vout == inp.prev_vout)
        {
            total_inputs = total_inputs.saturating_add(prev_out.value_sats);
            let base_script = strip_cashtokens_prefix(&prev_out.script_pubkey);
            if own_scripts.contains(base_script) {
                inputs_from_us = inputs_from_us.saturating_add(prev_out.value_sats);
            }
        } else {
            all_inputs_known = false;
            let proven_stranger = extract_p2pkh_script_pubkey_from_scriptsig(&inp.script_sig)
                .is_some_and(|spk| !own_scripts.contains(spk.as_slice()));
            if !proven_stranger {
                all_own_inputs_known = false;
            }
        }
    }

    let fee = if all_inputs_known && total_inputs >= total_outputs {
        Some(total_inputs - total_outputs)
    } else {
        None
    };
    let delta = (outputs_to_us as i128 - inputs_from_us as i128)
        .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
    (delta, fee, !all_own_inputs_known)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coin_selection::select_coins_send_max;
    use crate::hd::{derive_bch_address, derive_bch_signing_key};
    use crate::tx::build_and_sign_p2pkh_tx;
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
        fail_get_history: Mutex<bool>,
        fail_get_height_not_found: Mutex<bool>,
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
        tx_heights: Mutex<HashMap<String, Value>>,
        verbose_txs: Mutex<HashMap<String, Value>>,
        block_headers: Mutex<HashMap<u64, String>>,
        merkle_proofs: Mutex<HashMap<String, Value>>,
        cross_check_ok: Mutex<bool>,
        dsproofs: Mutex<HashSet<String>>,
        single_calls: Mutex<Vec<String>>,
        batch_calls: Mutex<Vec<(String, usize)>>,
        requested_raw_txids: Mutex<Vec<String>>,
        synced_dsproof_txids: Mutex<Vec<Vec<String>>>,
    }

    impl MockFulcrum {
        fn new() -> Self {
            Self {
                fail_listunspent: false,
                fail_get_history: Mutex::new(false),
                fail_get_height_not_found: Mutex::new(false),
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
                tx_heights: Mutex::new(HashMap::new()),
                verbose_txs: Mutex::new(HashMap::new()),
                block_headers: Mutex::new(HashMap::new()),
                merkle_proofs: Mutex::new(HashMap::new()),
                cross_check_ok: Mutex::new(true),
                dsproofs: Mutex::new(HashSet::new()),
                single_calls: Mutex::new(Vec::new()),
                batch_calls: Mutex::new(Vec::new()),
                requested_raw_txids: Mutex::new(Vec::new()),
                synced_dsproof_txids: Mutex::new(Vec::new()),
            }
        }

        fn with_protocol_v14() -> Self {
            let mut m = Self::new();
            m.protocol_ver_str = "1.4".into();
            m.protocol_ver = (1, 4);
            m
        }

        fn dispatch_rpc(&self, method: &str, params: Vec<Value>) -> BchResult<Value> {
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
                    if *self.fail_get_history.lock().unwrap() {
                        return Err(BchError::Electrum {
                            method: method.into(),
                            code: Some(-32000),
                            message: "history too large".into(),
                        });
                    }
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
                "blockchain.block.header" => {
                    let h = params[0].as_u64().unwrap_or(0);
                    self.block_headers
                        .lock()
                        .unwrap()
                        .get(&h)
                        .cloned()
                        .map(Value::String)
                        .ok_or_else(|| BchError::Electrum {
                            method: method.into(),
                            code: Some(-1),
                            message: format!("block header {h} not found"),
                        })
                }
                "blockchain.transaction.get_height" => {
                    if *self.fail_get_height_not_found.lock().unwrap() {
                        return Err(BchError::Electrum {
                            method: method.into(),
                            code: Some(-32601),
                            message: "unknown method blockchain.transaction.get_height".into(),
                        });
                    }
                    let txid = params[0].as_str().unwrap_or("");
                    Ok(self
                        .tx_heights
                        .lock()
                        .unwrap()
                        .get(txid)
                        .cloned()
                        .unwrap_or(Value::Null))
                }
                "blockchain.transaction.get_merkle" => {
                    let txid = params[0].as_str().unwrap_or("");
                    self.merkle_proofs
                        .lock()
                        .unwrap()
                        .get(txid)
                        .cloned()
                        .ok_or_else(|| BchError::Electrum {
                            method: method.into(),
                            code: Some(-1),
                            message: "merkle proof not found".into(),
                        })
                }
                "blockchain.transaction.get" => {
                    let txid = params[0].as_str().unwrap_or("");
                    let verbose = params.get(1).and_then(Value::as_bool).unwrap_or(false);
                    if !verbose {
                        self.requested_raw_txids
                            .lock()
                            .unwrap()
                            .push(txid.to_string());
                    }
                    if verbose {
                        return self
                            .verbose_txs
                            .lock()
                            .unwrap()
                            .get(txid)
                            .cloned()
                            .ok_or_else(|| BchError::Electrum {
                                method: method.into(),
                                code: Some(-5),
                                message: "verbose tx not found".into(),
                            });
                    }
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
    }

    #[async_trait(?Send)]
    impl BchFulcrumTransport for MockFulcrum {
        async fn call(&self, method: &str, params: Vec<Value>) -> BchResult<Value> {
            self.single_calls.lock().unwrap().push(method.to_string());
            self.dispatch_rpc(method, params)
        }

        async fn batch(
            &self,
            requests: Vec<crate::traits::BchRpcRequest>,
        ) -> BchResult<Vec<BchResult<Value>>> {
            if let Some(first) = requests.first() {
                self.batch_calls
                    .lock()
                    .unwrap()
                    .push((first.method.clone(), requests.len()));
            }
            let mut out = Vec::with_capacity(requests.len());
            for req in requests {
                out.push(self.dispatch_rpc(&req.method, req.params));
            }
            Ok(out)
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

        fn sync_dsproof_subscriptions(&self, txids: Vec<String>) {
            self.synced_dsproof_txids.lock().unwrap().push(txids);
        }

        async fn cross_check_block_header(
            &self,
            _height: u64,
            _expected_block_hash: &str,
        ) -> BchResult<bool> {
            Ok(*self.cross_check_ok.lock().unwrap())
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
        mock.histories.lock().unwrap().insert(
            recv1.scripthash.clone(),
            vec![json!({ "tx_hash": r1.txid, "height": 0 })],
        );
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
        mock.histories.lock().unwrap().insert(
            recv1.scripthash.clone(),
            vec![json!({ "tx_hash": sent.txid, "height": 0 })],
        );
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
            protocol_patch: 2,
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
            parsed_swept.lock_time, 0,
            "swept tx must use nLockTime = 0 (immune to server failover lag / rogue tip DoS)"
        );
        assert_eq!(
            parsed_swept.inputs[0].sequence,
            crate::tx::BCH_SEQUENCE_FINAL
        );
    }

    #[tokio::test]
    async fn sweep_wif_reports_remainder_for_over_100_utxos_and_cashtokens() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_750_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_sweep_remainder_test",
            storage,
            clock,
        )
        .await
        .unwrap();

        let wif_sk = bitcoin::secp256k1::SecretKey::from_slice(&[0x55u8; 32]).unwrap();
        let wif = bitcoin::PrivateKey::new(wif_sk, bitcoin::Network::Testnet).to_wif();
        let decoded_wif = decode_wif(&wif, BchNetwork::Chipnet).unwrap();

        // 1. 105 clean UTXOs + 2 uneconomical dust UTXOs -> sweeps 100, reports 5 remaining clean UTXOs.
        let mock = MockFulcrum::new();
        let mut rows = Vec::new();
        for i in 1..=105u32 {
            rows.push(json!({
                "tx_hash": format!("{i:064x}"),
                "tx_pos": 0,
                "value": 5_000,
                "height": 879_900
            }));
        }
        rows.push(json!({
            "tx_hash": format!("{:064x}", 1000u32),
            "tx_pos": 0,
            "value": 100,
            "height": 879_900
        }));
        rows.push(json!({
            "tx_hash": format!("{:064x}", 1001u32),
            "tx_pos": 0,
            "value": 120,
            "height": 879_900
        }));
        mock.unspents
            .lock()
            .unwrap()
            .insert(decoded_wif.scripthash.clone(), rows);

        let res = engine.sweep_wif(&mock, &wif, Some(1)).await.unwrap();
        let rem = res
            .sweep_remainder
            .expect("sweep_wif must populate sweep_remainder");
        assert_eq!(rem.remaining_clean_utxos, 5);
        assert_eq!(rem.skipped_cashtokens_utxos, 0);
        assert_eq!(rem.skipped_immature_coinbase_utxos, 0);
        assert_eq!(rem.skipped_uneconomical_utxos, 2);
        assert!(rem.has_unrecovered_funds());

        // 2. 2 clean UTXOs + 1 CashTokens UTXO -> sweeps 2, blocks tombstoning via skipped_cashtokens_utxos.
        let mock_tokens = MockFulcrum::new();
        mock_tokens.unspents.lock().unwrap().insert(
            decoded_wif.scripthash.clone(),
            vec![
                json!({
                    "tx_hash": "a1".repeat(32),
                    "tx_pos": 0,
                    "value": 10_000,
                    "height": 879_900
                }),
                json!({
                    "tx_hash": "a2".repeat(32),
                    "tx_pos": 0,
                    "value": 10_000,
                    "height": 879_900
                }),
                json!({
                    "tx_hash": "a3".repeat(32),
                    "tx_pos": 0,
                    "value": 1_000,
                    "height": 879_900,
                    "token_data": { "category": "bb".repeat(32), "amount": "100" }
                }),
            ],
        );
        let res_tok = engine.sweep_wif(&mock_tokens, &wif, Some(1)).await.unwrap();
        let rem_tok = res_tok.sweep_remainder.unwrap();
        assert_eq!(rem_tok.remaining_clean_utxos, 0);
        assert_eq!(rem_tok.skipped_cashtokens_utxos, 1);
        assert!(rem_tok.has_unrecovered_funds());

        // 3. 1 clean UTXO + 1 uneconomical UTXO -> fully recovered (uneconomical alone does not block).
        let mock_clean = MockFulcrum::new();
        mock_clean.unspents.lock().unwrap().insert(
            decoded_wif.scripthash.clone(),
            vec![
                json!({
                    "tx_hash": "c1".repeat(32),
                    "tx_pos": 0,
                    "value": 10_000,
                    "height": 879_900
                }),
                json!({
                    "tx_hash": "c2".repeat(32),
                    "tx_pos": 0,
                    "value": 50,
                    "height": 879_900
                }),
            ],
        );
        let res_clean = engine.sweep_wif(&mock_clean, &wif, Some(1)).await.unwrap();
        let rem_clean = res_clean.sweep_remainder.unwrap();
        assert_eq!(rem_clean.remaining_clean_utxos, 0);
        assert_eq!(rem_clean.skipped_cashtokens_utxos, 0);
        assert_eq!(rem_clean.skipped_immature_coinbase_utxos, 0);
        assert_eq!(rem_clean.skipped_uneconomical_utxos, 1);
        assert!(!rem_clean.has_unrecovered_funds());

        // 4. Empty WIF (0 UTXOs) -> InsufficientFunds { available: 0, required: 546 }.
        let mock_empty = MockFulcrum::new();
        let empty_err = engine.sweep_wif(&mock_empty, &wif, Some(1)).await;
        assert!(
            matches!(
                empty_err,
                Err(BchError::InsufficientFunds {
                    available: 0,
                    required: BCH_DUST_FLOOR_SATS
                })
            ),
            "empty WIF must return InsufficientFunds {{ available: 0, .. }}, got: {empty_err:?}"
        );

        // 5. High-fee CashTokens UTXO (`value_sats <= per_input_fee`) MUST still return
        //    CashTokensProtected and NEVER InsufficientFunds!
        let mock_small_token = MockFulcrum::new();
        mock_small_token.unspents.lock().unwrap().insert(
            decoded_wif.scripthash.clone(),
            vec![json!({
                "tx_hash": "d1".repeat(32),
                "tx_pos": 0,
                "value": 1_000,
                "height": 879_900,
                "token_data": { "category": "ee".repeat(32), "amount": "1" }
            })],
        );
        // At 10 sat/byte, per_input_fee = 1,490 > 1,000 sats.
        let tok_err = engine.sweep_wif(&mock_small_token, &wif, Some(10)).await;
        assert!(
            matches!(tok_err, Err(BchError::CashTokensProtected(_))),
            "CashTokens UTXO below per_input_fee must still fail closed with CashTokensProtected, got: {tok_err:?}"
        );

        // 6. Sub-dust clean UTXO + CashTokens UTXO MUST return CashTokensProtected (never DustOutput).
        let mock_dust_plus_token = MockFulcrum::new();
        mock_dust_plus_token.unspents.lock().unwrap().insert(
            decoded_wif.scripthash.clone(),
            vec![
                json!({
                    "tx_hash": "d2".repeat(32),
                    "tx_pos": 0,
                    "value": 400,
                    "height": 879_900
                }),
                json!({
                    "tx_hash": "d3".repeat(32),
                    "tx_pos": 0,
                    "value": 1_000,
                    "height": 879_900,
                    "token_data": { "category": "ff".repeat(32), "amount": "7" }
                }),
            ],
        );
        let dust_tok_err = engine.sweep_wif(&mock_dust_plus_token, &wif, Some(1)).await;
        assert!(
            matches!(dust_tok_err, Err(BchError::CashTokensProtected(_))),
            "sub-dust clean UTXO alongside CashTokens must fail closed with CashTokensProtected, got: {dust_tok_err:?}"
        );
    }

    #[test]
    fn sanitize_chain_tip_rejects_rogue_ceiling_and_heals_downward_on_reconnect() {
        let now = 1_750_000_000u64;
        // Ceiling at 1_750_000_000 is 792_772 + 109_750 + 10_975 + 1_000 = 914_497.
        let ceiling = max_plausible_chain_tip(now, BchNetwork::Mainnet);
        assert_eq!(ceiling, 914_497);

        // Rogue height above ceiling is rejected; honest current tip is preserved.
        assert_eq!(
            sanitize_chain_tip(950_000, 900_000, now, BchNetwork::Mainnet),
            900_000
        );

        // If a rogue server fed an elevated height inside the ceiling (e.g. 914_000),
        // reconnecting to an honest server reporting 900_000 MUST heal downward immediately!
        let poisoned = sanitize_chain_tip(914_000, 900_000, now, BchNetwork::Mainnet);
        assert_eq!(poisoned, 914_000);
        let healed = sanitize_chain_tip(900_000, poisoned, now, BchNetwork::Mainnet);
        assert_eq!(healed, 900_000);
    }

    #[tokio::test]
    async fn verify_payment_fails_closed_and_supports_get_height_and_verbose_fallbacks() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_700_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_verify_fallback_test",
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
                "tx_hash": "d1".repeat(32),
                "tx_pos": 0,
                "value": 50_000,
                "height": 879_990
            })],
        );
        engine.sync(&mock).await.unwrap();
        let sent = engine
            .send(&mock, &recv1.cashaddr, 5_000, None, None, None)
            .await
            .unwrap();

        // 1. batch_get_history succeeds but omits txid -> MUST fail closed (not treated as 0-conf!).
        let missing_err = verify_payment_to_address(
            &mock,
            BchNetwork::Chipnet,
            &sent.txid,
            std::slice::from_ref(&recv1.cashaddr),
            546,
            false,
        )
        .await
        .expect_err("tx absent from scripthash history must fail closed");
        assert!(matches!(
            missing_err,
            BchError::InvalidTx(ref msg) if msg.contains("not found in recipient scripthash history")
        ));

        // 2. batch_get_history errors ("history too large") and get_height returns null -> fail closed!
        *mock.fail_get_history.lock().unwrap() = true;
        let unknown_err = verify_payment_to_address(
            &mock,
            BchNetwork::Chipnet,
            &sent.txid,
            std::slice::from_ref(&recv1.cashaddr),
            546,
            false,
        )
        .await
        .expect_err("null get_height fallback must fail closed");
        assert!(matches!(
            unknown_err,
            BchError::InvalidTx(ref msg) if msg.contains("unknown")
        ));

        // 3. batch_get_history errors, Tier-1 get_height returns 0 (mempool) -> valid 0-conf!
        mock.tx_heights
            .lock()
            .unwrap()
            .insert(sent.txid.clone(), json!(0));
        let mempool_ver = verify_payment_to_address(
            &mock,
            BchNetwork::Chipnet,
            &sent.txid,
            std::slice::from_ref(&recv1.cashaddr),
            546,
            false,
        )
        .await
        .unwrap();
        assert!(!mempool_ver.confirmed);
        assert_eq!(mempool_ver.confirmations, 0);

        // Construct a valid Chipnet 1-tx block header at height 879_995 committing `sent.txid`
        // (iterating nonce until SHA256d satisfies `0x207fffff` PoW target).
        let mut txid_le = hex::decode(&sent.txid).unwrap();
        txid_le.reverse();
        let mut hdr_bytes = [0u8; 80];
        hdr_bytes[36..68].copy_from_slice(&txid_le);
        hdr_bytes[68..72].copy_from_slice(&1_700_000_123u32.to_le_bytes());
        hdr_bytes[72..76].copy_from_slice(&0x207f_ffffu32.to_le_bytes());
        let (hdr_hex, hdr_info) = (0u32..1024)
            .find_map(|nonce| {
                hdr_bytes[76..80].copy_from_slice(&nonce.to_le_bytes());
                let hex_str = hex::encode(hdr_bytes);
                crate::fulcrum::decode_block_header_for_network(
                    BchNetwork::Chipnet,
                    879_995,
                    &hex_str,
                )
                .ok()
                .map(|info| (hex_str, info))
            })
            .expect("synthetic Chipnet header should satisfy 0x207fffff PoW within a few nonces");
        mock.block_headers
            .lock()
            .unwrap()
            .insert(879_995, hdr_hex);
        mock.merkle_proofs.lock().unwrap().insert(
            sent.txid.clone(),
            json!({ "block_height": 879_995, "pos": 0, "merkle": [] }),
        );

        // 4. Tier-1 get_height returns confirmed height 879_995 -> verified confirmed + SPV Merkle!
        mock.tx_heights
            .lock()
            .unwrap()
            .insert(sent.txid.clone(), json!(879_995));
        let conf_ver = verify_payment_to_address(
            &mock,
            BchNetwork::Chipnet,
            &sent.txid,
            std::slice::from_ref(&recv1.cashaddr),
            546,
            true,
        )
        .await
        .unwrap();
        assert!(conf_ver.confirmed);
        assert_eq!(conf_ver.block_height, Some(879_995));
        assert_eq!(conf_ver.block_time, Some(1_700_000_123));
        assert_eq!(conf_ver.confirmations, 6);
        assert!(conf_ver.spv_merkle_verified);

        // 5. Dual-server SPV cross-check disagreement must fail closed when require_spv_if_confirmed = true!
        *mock.cross_check_ok.lock().unwrap() = false;
        let xcheck_err = verify_payment_to_address(
            &mock,
            BchNetwork::Chipnet,
            &sent.txid,
            std::slice::from_ref(&recv1.cashaddr),
            546,
            true,
        )
        .await
        .expect_err("SPV header cross-check mismatch must fail closed");
        assert!(matches!(
            xcheck_err,
            BchError::InvalidTx(ref msg) if msg.contains("cross-check mismatch")
        ));
        *mock.cross_check_ok.lock().unwrap() = true;

        // 6. Tier-2 fallback: get_height returns -32601 -> falls back to verbose tx + header hash match
        //    (testing tip race where confs=7 gives base_h=879_994 and probing h+1 resolves 879_995).
        *mock.fail_get_height_not_found.lock().unwrap() = true;
        mock.verbose_txs.lock().unwrap().insert(
            sent.txid.clone(),
            json!({ "confirmations": 7, "blockhash": hdr_info.block_hash }),
        );
        let verbose_ver = verify_payment_to_address(
            &mock,
            BchNetwork::Chipnet,
            &sent.txid,
            std::slice::from_ref(&recv1.cashaddr),
            546,
            true,
        )
        .await
        .unwrap();
        assert!(verbose_ver.confirmed);
        assert_eq!(verbose_ver.block_height, Some(879_995));
        assert!(verbose_ver.spv_merkle_verified);

        // Mismatched verbose blockhash must fail closed.
        mock.verbose_txs.lock().unwrap().insert(
            sent.txid.clone(),
            json!({ "confirmations": 6, "blockhash": "ff".repeat(32) }),
        );
        let bad_bh = verify_payment_to_address(
            &mock,
            BchNetwork::Chipnet,
            &sent.txid,
            std::slice::from_ref(&recv1.cashaddr),
            546,
            false,
        )
        .await
        .expect_err("verbose blockhash mismatch must fail closed");
        assert!(matches!(
            bad_bh,
            BchError::InvalidTx(ref msg) if msg.contains("did not match")
        ));
    }

    #[tokio::test]
    async fn sync_iteratively_expands_bip44_gap_addresses_in_single_pass() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_700_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_gap_expand_test",
            storage,
            clock,
        )
        .await
        .unwrap();

        let seed = mnemonic_to_seed(TEST_MNEMONIC).unwrap();
        let ext19 = derive_bch_address(
            &seed,
            BchNetwork::Chipnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            19,
        )
        .unwrap();
        let ext35 = derive_bch_address(
            &seed,
            BchNetwork::Chipnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            35,
        )
        .unwrap();
        let chg15 = derive_bch_address(
            &seed,
            BchNetwork::Chipnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::Change,
            15,
        )
        .unwrap();
        let chg25 = derive_bch_address(
            &seed,
            BchNetwork::Chipnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::Change,
            25,
        )
        .unwrap();

        let mock = MockFulcrum::new();
        {
            let mut u = mock.unspents.lock().unwrap();
            u.insert(
                ext19.scripthash.clone(),
                vec![json!({ "tx_hash": "e1".repeat(32), "tx_pos": 0, "value": 10_000, "height": 879_990 })],
            );
            u.insert(
                ext35.scripthash.clone(),
                vec![json!({ "tx_hash": "e2".repeat(32), "tx_pos": 0, "value": 20_000, "height": 879_991 })],
            );
            u.insert(
                chg15.scripthash.clone(),
                vec![json!({ "tx_hash": "c1".repeat(32), "tx_pos": 0, "value": 5_000, "height": 879_992 })],
            );
            u.insert(
                chg25.scripthash.clone(),
                vec![json!({ "tx_hash": "c2".repeat(32), "tx_pos": 0, "value": 15_000, "height": 879_993 })],
            );
        }

        // Single sync() MUST iteratively discover ext19 -> ext35 AND chg15 -> chg25!
        let bal = engine.sync(&mock).await.unwrap();
        assert_eq!(bal.spendable_sats, 50_000);
        assert_eq!(engine.state().next_receive_index, 36);
        assert_eq!(engine.state().next_change_index, 26);
        assert_eq!(engine.state().utxos.len(), 4);
    }

    #[tokio::test]
    async fn sync_skips_stranger_p2pkh_parent_fetches_and_flags_incomplete_own_spend() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_700_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_stranger_parent_test",
            storage,
            clock,
        )
        .await
        .unwrap();

        let seed = mnemonic_to_seed(TEST_MNEMONIC).unwrap();
        let recv0 = engine.current_receive_address().unwrap();
        let recv0_spk = hex::decode(&recv0.script_pubkey_hex).unwrap();
        let (own_sk, own_pk) = derive_bch_signing_key(
            &seed,
            BchNetwork::Chipnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            0,
        )
        .unwrap();
        let chg0 = derive_bch_address(
            &seed,
            BchNetwork::Chipnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::Change,
            0,
        )
        .unwrap();
        let chg0_spk = hex::decode(&chg0.script_pubkey_hex).unwrap();

        // Build a stranger's keypair (not in our HD wallet).
        let stranger_sk = bitcoin::secp256k1::SecretKey::from_slice(&[0x99u8; 32]).unwrap();
        let stranger_wif = bitcoin::PrivateKey::new(stranger_sk, bitcoin::Network::Testnet).to_wif();
        let stranger = decode_wif(&stranger_wif, BchNetwork::Chipnet).unwrap();

        // 1. Incoming tx signed by stranger paying 15,000 sats to our recv0 (stranger parent NOT in mock).
        let stranger_prev_txid = "f1".repeat(32);
        let incoming_tx = build_and_sign_p2pkh_tx(
            &[SigningInputSpec {
                prev_txid: stranger_prev_txid.clone(),
                prev_vout: 0,
                value_sats: 20_000,
                prev_script_pubkey: stranger.script_pubkey.clone(),
                secret_key: Zeroizing::new(*stranger.secret_key),
                pubkey_bytes: stranger.pubkey_bytes.clone(),
            }],
            &[
                TxOutputSpec {
                    value_sats: 15_000,
                    script_pubkey: recv0_spk.clone(),
                },
                TxOutputSpec {
                    value_sats: 4_700,
                    script_pubkey: stranger.script_pubkey.clone(),
                },
            ],
            0,
        )
        .unwrap();

        // 2. Outgoing tx signed by OUR key sending 5,000 to stranger + 9,700 change to chg0,
        //    whose OWN parent txid is missing from Fulcrum!
        let missing_own_parent = "f2".repeat(32);
        let outgoing_tx = build_and_sign_p2pkh_tx(
            &[SigningInputSpec {
                prev_txid: missing_own_parent.clone(),
                prev_vout: 0,
                value_sats: 15_000,
                prev_script_pubkey: recv0_spk,
                secret_key: Zeroizing::new(*own_sk),
                pubkey_bytes: own_pk,
            }],
            &[
                TxOutputSpec {
                    value_sats: 5_000,
                    script_pubkey: stranger.script_pubkey,
                },
                TxOutputSpec {
                    value_sats: 9_700,
                    script_pubkey: chg0_spk,
                },
            ],
            0,
        )
        .unwrap();

        // 3. Uncached history entry whose raw tx itself is missing from Fulcrum.
        let uncached_txid = "f3".repeat(32);

        let mock = MockFulcrum::new();
        {
            let mut r = mock.raw_txs.lock().unwrap();
            r.insert(incoming_tx.txid.clone(), incoming_tx.raw_tx_hex.clone());
            r.insert(outgoing_tx.txid.clone(), outgoing_tx.raw_tx_hex.clone());
        }
        mock.histories.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![
                json!({ "tx_hash": incoming_tx.txid, "height": 879_995 }),
                json!({ "tx_hash": outgoing_tx.txid, "height": 879_996 }),
                json!({ "tx_hash": uncached_txid, "height": 879_994 }),
            ],
        );

        engine.sync(&mock).await.unwrap();

        // Stranger's parent tx MUST NOT have been requested from Fulcrum!
        let requested = mock.requested_raw_txids.lock().unwrap().clone();
        assert!(
            !requested.contains(&stranger_prev_txid),
            "stranger P2PKH parent tx must never be fetched"
        );
        // Our own missing parent tx WAS requested (and failed), so outgoing tx is flagged incomplete.
        assert!(requested.contains(&missing_own_parent));

        let hist = &engine.state().history;
        let inc_entry = hist.iter().find(|h| h.txid == incoming_tx.txid).unwrap();
        assert_eq!(inc_entry.net_delta_sats, 15_000);
        assert!(!inc_entry.amount_incomplete);

        let out_entry = hist.iter().find(|h| h.txid == outgoing_tx.txid).unwrap();
        assert!(
            out_entry.amount_incomplete,
            "outgoing spend with unresolved own parent must be flagged amount_incomplete"
        );

        let unc_entry = hist.iter().find(|h| h.txid == uncached_txid).unwrap();
        assert!(
            unc_entry.amount_incomplete,
            "history entry absent from tx_cache must be flagged amount_incomplete"
        );
    }

    #[tokio::test]
    async fn sync_and_sweep_use_batched_rpcs_instead_of_sequential_loops() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_700_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_batched_rpc_test",
            storage,
            clock,
        )
        .await
        .unwrap();

        let recv0 = engine.current_receive_address().unwrap();
        let mock = MockFulcrum::new();

        // Populate 2 confirmed txs at distinct heights + 1 unconfirmed tx + valid headers.
        let mut hdr = [0u8; 80];
        hdr[68..72].copy_from_slice(&1_700_000_100u32.to_le_bytes());
        hdr[72..76].copy_from_slice(&0x207f_ffffu32.to_le_bytes());
        let hdr_hex = (0u32..1024)
            .find_map(|nonce| {
                hdr[76..80].copy_from_slice(&nonce.to_le_bytes());
                let h = hex::encode(hdr);
                crate::fulcrum::decode_block_header_for_network(BchNetwork::Chipnet, 879_990, &h)
                    .ok()
                    .map(|_| h)
            })
            .unwrap();
        mock.block_headers.lock().unwrap().insert(879_990, hdr_hex.clone());
        mock.block_headers.lock().unwrap().insert(879_991, hdr_hex);
        mock.histories.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![
                json!({ "tx_hash": "b1".repeat(32), "height": 879_990 }),
                json!({ "tx_hash": "b2".repeat(32), "height": 879_991 }),
                json!({ "tx_hash": "b3".repeat(32), "height": 0 }),
            ],
        );

        engine.sync(&mock).await.unwrap();

        let singles = mock.single_calls.lock().unwrap().clone();
        assert!(
            !singles.iter().any(|m| {
                m == "blockchain.transaction.get"
                    || m == "blockchain.block.header"
                    || m == "blockchain.transaction.dsproof.get"
            }),
            "sync() must use batched RPCs instead of sequential single calls; saw singles: {singles:?}"
        );
        let batches = mock.batch_calls.lock().unwrap().clone();
        assert!(batches.iter().any(|(m, _)| m == "blockchain.transaction.get"));
        assert!(batches.iter().any(|(m, _)| m == "blockchain.block.header"));
        assert!(batches.iter().any(|(m, _)| m == "blockchain.transaction.dsproof.get"));

        // Verify sweep_wif also batches raw transaction lookups.
        let wif_sk = bitcoin::secp256k1::SecretKey::from_slice(&[0x66u8; 32]).unwrap();
        let wif = bitcoin::PrivateKey::new(wif_sk, bitcoin::Network::Testnet).to_wif();
        let decoded_wif = decode_wif(&wif, BchNetwork::Chipnet).unwrap();
        let sweep_mock = MockFulcrum::new();
        sweep_mock.unspents.lock().unwrap().insert(
            decoded_wif.scripthash.clone(),
            vec![
                json!({ "tx_hash": "d1".repeat(32), "tx_pos": 0, "value": 5_000, "height": 879_900 }),
                json!({ "tx_hash": "d2".repeat(32), "tx_pos": 0, "value": 6_000, "height": 879_901 }),
            ],
        );
        engine.sweep_wif(&sweep_mock, &wif, Some(1)).await.unwrap();
        let sweep_singles = sweep_mock.single_calls.lock().unwrap().clone();
        assert!(
            !sweep_singles.iter().any(|m| m == "blockchain.transaction.get"),
            "sweep_wif must batch raw tx lookups; saw singles: {sweep_singles:?}"
        );
        let sweep_batches = sweep_mock.batch_calls.lock().unwrap().clone();
        assert!(sweep_batches
            .iter()
            .any(|(m, n)| m == "blockchain.transaction.get" && *n == 2));
    }

    #[tokio::test]
    async fn send_once_and_send_many_enforce_p2sh32_576_sat_dust_floor() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_700_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_p2sh32_dust_test",
            storage,
            clock,
        )
        .await
        .unwrap();

        let recv0 = engine.current_receive_address().unwrap();
        let mock = MockFulcrum::new();
        mock.unspents.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![json!({
                "tx_hash": "a9".repeat(32),
                "tx_pos": 0,
                "value": 50_000,
                "height": 879_990
            })],
        );
        engine.sync(&mock).await.unwrap();

        let p2sh32_addr = nostrblue_protocol::bch_tips::encode_cashaddr_raw(
            nostrblue_protocol::bch_tips::CashAddrNetwork::Testnet,
            nostrblue_protocol::bch_tips::CashAddrType::P2sh32,
            false,
            &[0x33u8; 32],
        )
        .unwrap();

        // 575 sats to P2SH32 MUST fail with DustOutput { dust_floor: 576 }.
        assert!(matches!(
            engine.send(&mock, &p2sh32_addr, 575, None, None, Some(1)).await,
            Err(BchError::DustOutput {
                amount: 575,
                dust_floor: 576
            })
        ));
        assert!(matches!(
            engine
                .send_many(
                    &mock,
                    &[BchOutputRecipient {
                        cashaddr: p2sh32_addr.clone(),
                        amount_sats: 575,
                    }],
                    None,
                    None,
                    Some(1),
                )
                .await,
            Err(BchError::DustOutput {
                amount: 575,
                dust_floor: 576
            })
        ));

        // 576 sats to P2SH32 MUST succeed!
        let sent = engine
            .send(&mock, &p2sh32_addr, 576, None, None, Some(1))
            .await
            .unwrap();
        assert_eq!(sent.amount_sats, 576);
    }

    #[tokio::test]
    async fn sweep_wif_preserves_tentative_receive_index_rolls_back_rejection_and_tracks_ambiguous_wal() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_750_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_sweep_wal_test",
            storage,
            clock,
        )
        .await
        .unwrap();

        let wif_sk = bitcoin::secp256k1::SecretKey::from_slice(&[0x71u8; 32]).unwrap();
        let wif = bitcoin::PrivateKey::new(wif_sk, bitcoin::Network::Testnet).to_wif();
        let decoded_wif = decode_wif(&wif, BchNetwork::Chipnet).unwrap();
        assert_eq!(engine.state().next_receive_index, 0);

        // 1. Pre-broadcast dust failure MUST NOT increment `next_receive_index` or leave a WAL entry.
        // 1-in 1-out sweep is ~193 bytes -> at 1 sat/B, 600 sats input nets 407 sats (< 546 dust).
        let mock_dust = MockFulcrum::new();
        mock_dust.unspents.lock().unwrap().insert(
            decoded_wif.scripthash.clone(),
            vec![json!({
                "tx_hash": "91".repeat(32),
                "tx_pos": 0,
                "value": 600,
                "height": 879_900
            })],
        );
        let dust_err = engine.sweep_wif(&mock_dust, &wif, Some(1)).await;
        assert!(matches!(dust_err, Err(BchError::DustOutput { .. })));
        assert_eq!(
            engine.state().next_receive_index,
            0,
            "failed pre-broadcast sweep validation must not burn next_receive_index"
        );
        assert!(engine.state().pending_outgoing.is_empty());

        // 2. Definite BroadcastRejected MUST remove WAL entry AND roll back `next_receive_index`.
        let mock_rej = MockFulcrum::new();
        *mock_rej.fail_broadcast_rejected.lock().unwrap() = true;
        mock_rej.unspents.lock().unwrap().insert(
            decoded_wif.scripthash.clone(),
            vec![json!({
                "tx_hash": "92".repeat(32),
                "tx_pos": 0,
                "value": 10_000,
                "height": 879_900
            })],
        );
        let rej_err = engine.sweep_wif(&mock_rej, &wif, Some(1)).await;
        assert!(matches!(rej_err, Err(BchError::BroadcastRejected { .. })));
        assert_eq!(
            engine.state().next_receive_index,
            0,
            "definite BroadcastRejected must roll back next_receive_index"
        );
        assert!(engine.state().pending_outgoing.is_empty());

        // 3. BroadcastAmbiguous MUST keep WAL entry (`Ambiguous`, `is_sweep = true`, rebroadcastable
        //    `raw_tx_hex`, empty `spent_outpoints`), keep `pending_outgoing_sats == 0`, push live
        //    DSProof subscription, and materialize swept UTXO on `rebroadcast_pending_tx`.
        let mock_amb = MockFulcrum::new();
        *mock_amb.fail_broadcast_ambiguous.lock().unwrap() = true;
        mock_amb.unspents.lock().unwrap().insert(
            decoded_wif.scripthash.clone(),
            vec![json!({
                "tx_hash": "93".repeat(32),
                "tx_pos": 0,
                "value": 12_000,
                "height": 879_900
            })],
        );
        let amb_err = engine.sweep_wif(&mock_amb, &wif, Some(1)).await;
        assert!(matches!(amb_err, Err(BchError::BroadcastAmbiguous(_))));
        assert_eq!(engine.state().next_receive_index, 1);
        assert_eq!(engine.state().pending_outgoing.len(), 1);
        assert_eq!(
            engine.balance_summary().pending_outgoing_sats,
            0,
            "incoming sweep WAL entry must not inflate pending_outgoing_sats"
        );
        let (sweep_txid, wal) = engine.state().pending_outgoing.iter().next().unwrap();
        let sweep_txid = sweep_txid.clone();
        assert_eq!(wal.status, PendingTxStatus::Ambiguous);
        assert!(wal.is_sweep);
        assert!(wal.spent_outpoints.is_empty());
        assert!(wal.raw_tx_hex.is_some());
        assert!(
            mock_amb
                .synced_dsproof_txids
                .lock()
                .unwrap()
                .last()
                .is_some_and(|list| list.contains(&sweep_txid)),
            "ambiguous sweep must subscribe to live DSProof updates"
        );

        // Rebroadcasting the ambiguous sweep succeeds and materializes the swept UTXO!
        *mock_amb.fail_broadcast_ambiguous.lock().unwrap() = false;
        let accepted = engine
            .rebroadcast_pending_tx(&mock_amb, &sweep_txid)
            .await
            .unwrap();
        assert_eq!(accepted, sweep_txid);
        assert_eq!(
            engine.state().pending_outgoing.get(&sweep_txid).unwrap().status,
            PendingTxStatus::BroadcastAccepted
        );
        assert!(engine.balance_summary().spendable_sats > 11_000);
        assert!(engine.state().pending_sweeps.contains_key(&sweep_txid));
    }

    #[tokio::test]
    async fn verify_payment_with_expected_vout_pins_exact_output_and_rejects_mismatch() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_700_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_expected_vout_test",
            storage,
            clock,
        )
        .await
        .unwrap();

        let recv0 = engine.current_receive_address().unwrap();
        let seed = mnemonic_to_seed(TEST_MNEMONIC).unwrap();
        let recv1 = derive_bch_address(
            &seed,
            BchNetwork::Chipnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            1,
        )
        .unwrap();
        let recv2 = derive_bch_address(
            &seed,
            BchNetwork::Chipnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            2,
        )
        .unwrap();

        let mock = MockFulcrum::new();
        mock.unspents.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![json!({
                "tx_hash": "e8".repeat(32),
                "tx_pos": 0,
                "value": 50_000,
                "height": 879_990
            })],
        );
        engine.sync(&mock).await.unwrap();

        // Build a single tx with TWO distinct outputs to recv1 (vout 0 = 2_000, vout 1 = 5_000)
        // plus one output to recv2 (vout 2 = 3_000).
        let sent = engine
            .send_many(
                &mock,
                &[
                    BchOutputRecipient {
                        cashaddr: recv1.cashaddr.clone(),
                        amount_sats: 2_000,
                    },
                    BchOutputRecipient {
                        cashaddr: recv1.cashaddr.clone(),
                        amount_sats: 5_000,
                    },
                    BchOutputRecipient {
                        cashaddr: recv2.cashaddr.clone(),
                        amount_sats: 3_000,
                    },
                ],
                None,
                None,
                Some(1),
            )
            .await
            .unwrap();
        mock.histories.lock().unwrap().insert(
            recv1.scripthash.clone(),
            vec![json!({ "tx_hash": sent.txid, "height": 0 })],
        );

        // expected_vout = None aggregates both recv1 outputs (2_000 + 5_000 = 7_000) under vout 0
        // and exposes every contributing `(vout, value_sats)` pair in `matched_outputs`.
        let agg = verify_payment_to_address_with_vout(
            &mock,
            BchNetwork::Chipnet,
            &sent.txid,
            std::slice::from_ref(&recv1.cashaddr),
            546,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(agg.matched_vout, 0);
        assert_eq!(agg.paid_sats, 7_000);
        assert_eq!(agg.matched_outputs, vec![(0, 2_000), (1, 5_000)]);

        // expected_vout = Some(0) strictly checks only vout 0 (2_000 sats).
        let v0 = verify_payment_to_address_with_vout(
            &mock,
            BchNetwork::Chipnet,
            &sent.txid,
            std::slice::from_ref(&recv1.cashaddr),
            546,
            Some(0),
            false,
        )
        .await
        .unwrap();
        assert_eq!(v0.matched_vout, 0);
        assert_eq!(v0.paid_sats, 2_000);
        assert_eq!(v0.matched_outputs, vec![(0, 2_000)]);

        // expected_vout = Some(1) strictly checks only vout 1 (5_000 sats).
        let v1 = verify_payment_to_address_with_vout(
            &mock,
            BchNetwork::Chipnet,
            &sent.txid,
            std::slice::from_ref(&recv1.cashaddr),
            546,
            Some(1),
            false,
        )
        .await
        .unwrap();
        assert_eq!(v1.matched_vout, 1);
        assert_eq!(v1.paid_sats, 5_000);
        assert_eq!(v1.matched_outputs, vec![(1, 5_000)]);

        // expected_vout = Some(2) pays recv2, NOT recv1 -> must fail closed!
        let wrong_vout = verify_payment_to_address_with_vout(
            &mock,
            BchNetwork::Chipnet,
            &sent.txid,
            std::slice::from_ref(&recv1.cashaddr),
            546,
            Some(2),
            false,
        )
        .await
        .expect_err("wrong expected_vout must fail closed");
        assert!(matches!(wrong_vout, BchError::InvalidTx(ref m) if m.contains("vout 2")));

        // Out-of-range expected_vout must fail closed!
        assert!(
            verify_payment_to_address_with_vout(
                &mock,
                BchNetwork::Chipnet,
                &sent.txid,
                std::slice::from_ref(&recv1.cashaddr),
                546,
                Some(99),
                false,
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn engine_syncs_unconfirmed_dsproof_subscriptions_and_redacts_debug() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_700_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_dsproof_sub_wiring_test",
            storage,
            clock,
        )
        .await
        .unwrap();

        let dbg = format!("{engine:?}");
        assert!(dbg.contains("[REDACTED]"));
        assert!(!dbg.contains("xprv"));

        let recv0 = engine.current_receive_address().unwrap();
        let unconf_txid = "ab".repeat(32);
        let mock = MockFulcrum::new();
        mock.histories.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![json!({ "tx_hash": unconf_txid, "height": 0 })],
        );

        engine.sync(&mock).await.unwrap();
        assert_eq!(engine.unconfirmed_txids(), vec![unconf_txid.clone()]);
        assert_eq!(
            mock.synced_dsproof_txids.lock().unwrap().last().cloned(),
            Some(vec![unconf_txid.clone()])
        );

        // Once the tx confirms, sync updates DSProof subscriptions with an empty set so the
        // transport emits `blockchain.transaction.dsproof.unsubscribe`.
        mock.histories.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![json!({ "tx_hash": unconf_txid, "height": 880_001 })],
        );
        engine.sync(&mock).await.unwrap();
        assert!(engine.unconfirmed_txids().is_empty());
        assert_eq!(
            mock.synced_dsproof_txids.lock().unwrap().last().cloned(),
            Some(Vec::new())
        );
    }

    #[tokio::test]
    async fn sweep_prioritizes_largest_utxos_and_guards_tombstone_at_elevated_fee_and_coinbase() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_750_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_sweep_p0_09_test",
            storage,
            clock,
        )
        .await
        .unwrap();

        let wif_sk = bitcoin::secp256k1::SecretKey::from_slice(&[0x77u8; 32]).unwrap();
        let wif = bitcoin::PrivateKey::new(wif_sk, bitcoin::Network::Testnet).to_wif();
        let decoded_wif = decode_wif(&wif, BchNetwork::Chipnet).unwrap();

        // 1. 100 small economical UTXOs (150 sats each -> net < dust) followed by UTXO #101 holding
        //    10,000,000 sats: descending sort MUST prioritize #101 and sweep cleanly!
        let mock_big_last = MockFulcrum::new();
        let mut rows = Vec::new();
        for i in 1..=100u32 {
            rows.push(json!({
                "tx_hash": format!("{i:064x}"),
                "tx_pos": 0,
                "value": 150,
                "height": 879_900
            }));
        }
        rows.push(json!({
            "tx_hash": format!("{:064x}", 999u32),
            "tx_pos": 0,
            "value": 10_000_000,
            "height": 879_900
        }));
        mock_big_last
            .unspents
            .lock()
            .unwrap()
            .insert(decoded_wif.scripthash.clone(), rows);
        let swept = engine.sweep_wif(&mock_big_last, &wif, Some(1)).await.unwrap();
        assert!(swept.amount_sats > 9_900_000);
        assert_eq!(
            swept.sweep_remainder.as_ref().map(|r| r.remaining_clean_utxos),
            Some(1)
        );

        // 2. 101 tiny economical UTXOs (150 sats each -> selected 100 net < dust, while #101 remains):
        //    execute_sweep_tx MUST fail closed with InvalidTx (NEVER DustOutput!).
        let mock_101_tiny = MockFulcrum::new();
        let tiny_rows: Vec<Value> = (1..=101u32)
            .map(|i| {
                json!({
                    "tx_hash": format!("{i:064x}"),
                    "tx_pos": 0,
                    "value": 150,
                    "height": 879_900
                })
            })
            .collect();
        mock_101_tiny
            .unspents
            .lock()
            .unwrap()
            .insert(decoded_wif.scripthash.clone(), tiny_rows);
        let err_101 = engine.sweep_wif(&mock_101_tiny, &wif, Some(1)).await;
        assert!(
            matches!(err_101, Err(BchError::InvalidTx(_))),
            "remaining_clean_utxos > 0 must block DustOutput, got: {err_101:?}"
        );

        // 3. 50 x 5,000-sat UTXOs at elevated 50 sat/B (`state.fee_rate_sat_per_byte == 50`):
        //    MUST fail closed with InvalidTx (NEVER InsufficientFunds { available: 0 } or DustOutput!).
        engine.state.fee_rate_sat_per_byte = MAX_SAFE_FEE_PER_BYTE;
        let mock_high_fee = MockFulcrum::new();
        let med_rows: Vec<Value> = (1..=50u32)
            .map(|i| {
                json!({
                    "tx_hash": format!("{i:064x}"),
                    "tx_pos": 0,
                    "value": 5_000,
                    "height": 879_900
                })
            })
            .collect();
        mock_high_fee
            .unspents
            .lock()
            .unwrap()
            .insert(decoded_wif.scripthash.clone(), med_rows);
        let high_fee_err = engine.sweep_wif(&mock_high_fee, &wif, None).await;
        assert!(
            matches!(high_fee_err, Err(BchError::InvalidTx(_))),
            "elevated fee rate skipping spendable UTXOs must fail closed with InvalidTx, got: {high_fee_err:?}"
        );
        engine.state.fee_rate_sat_per_byte = DEFAULT_MIN_FEE_PER_BYTE;

        // 4. Only 100-sat sub-fee UTXOs at 1 sat/B MUST return DustOutput (not InsufficientFunds { available: 0 }).
        let mock_sub_fee = MockFulcrum::new();
        mock_sub_fee.unspents.lock().unwrap().insert(
            decoded_wif.scripthash.clone(),
            vec![json!({
                "tx_hash": "b1".repeat(32),
                "tx_pos": 0,
                "value": 100,
                "height": 879_900
            })],
        );
        let sub_fee_err = engine.sweep_wif(&mock_sub_fee, &wif, Some(1)).await;
        assert!(
            matches!(
                sub_fee_err,
                Err(BchError::DustOutput {
                    amount: 100,
                    dust_floor: BCH_DUST_FLOOR_SATS
                })
            ),
            "sub-fee UTXOs at 1 sat/B must return DustOutput, got: {sub_fee_err:?}"
        );

        // 5. Fulcrum >= 1.5 fail-closed coinbase check: confirmed UTXO with < 100 confirmations
        //    whose raw tx lookup fails MUST abort with InvalidTx rather than sweeping or tombstoning.
        let mock_unverified_cb = MockFulcrum::new();
        mock_unverified_cb.unspents.lock().unwrap().insert(
            decoded_wif.scripthash.clone(),
            vec![json!({
                "tx_hash": "c9".repeat(32),
                "tx_pos": 0,
                "value": 50_000,
                "height": 879_950
            })],
        );
        let cb_err = engine.sweep_wif(&mock_unverified_cb, &wif, Some(1)).await;
        assert!(
            matches!(cb_err, Err(BchError::InvalidTx(ref m)) if m.contains("coinbase maturity")),
            "Fulcrum >= 1.5 must fail closed when raw tx unavailable for <100-conf UTXO, got: {cb_err:?}"
        );

        // 6. External mnemonic sweep sorts descending across External + Change chains.
        let ext_phrase = "legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth title";
        let ext_seed = mnemonic_to_seed(ext_phrase).unwrap();
        let ext_deriver = BchAccountDeriver::from_seed(
            &ext_seed,
            BchNetwork::Chipnet,
            BchDerivationScheme::StandardBip44Coin145,
        )
        .unwrap();
        let ext0 = ext_deriver.derive_address(BchChain::External, 0).unwrap();
        let chg0 = ext_deriver.derive_address(BchChain::Change, 0).unwrap();
        let mock_ext = MockFulcrum::new();
        let small_ext_rows: Vec<Value> = (1..=100u32)
            .map(|i| {
                json!({
                    "tx_hash": format!("{i:064x}"),
                    "tx_pos": 0,
                    "value": 150,
                    "height": 879_900
                })
            })
            .collect();
        mock_ext
            .unspents
            .lock()
            .unwrap()
            .insert(ext0.scripthash.clone(), small_ext_rows);
        mock_ext.unspents.lock().unwrap().insert(
            chg0.scripthash.clone(),
            vec![json!({
                "tx_hash": "f7".repeat(32),
                "tx_pos": 0,
                "value": 5_000_000,
                "height": 879_900
            })],
        );
        let ext_swept = engine
            .sweep_external_mnemonic(&mock_ext, ext_phrase, BchDerivationScheme::StandardBip44Coin145, Some(1))
            .await
            .unwrap();
        assert!(ext_swept.amount_sats > 4_900_000);
        assert_eq!(
            ext_swept.sweep_remainder.as_ref().map(|r| r.remaining_clean_utxos),
            Some(1)
        );
    }

    #[tokio::test]
    async fn ecdsa_sends_and_sweeps_succeed_at_max_safe_fee_rate_50_sat_per_byte() {
        let storage = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let clock = Arc::new(FixedClock(1_750_000_000));
        let mut engine = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_max_fee_rate_50_test",
            storage,
            clock,
        )
        .await
        .unwrap();

        let recv0 = engine.current_receive_address().unwrap();
        let mock = MockFulcrum::new();
        mock.unspents.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![json!({
                "tx_hash": "a5".repeat(32),
                "tx_pos": 0,
                "value": 500_000,
                "height": 879_900
            })],
        );
        engine.sync(&mock).await.unwrap();

        // 1. Standard ECDSA send with change at MAX_SAFE_FEE_PER_BYTE (50 sat/B).
        let sent = engine
            .send(&mock, &recv0.cashaddr, 50_000, None, None, Some(MAX_SAFE_FEE_PER_BYTE))
            .await
            .expect("ECDSA send at 50 sat/B must not trigger FeeCeilingExceeded");
        assert!(sent.size_bytes <= 226);

        // 2. ECDSA send with absorbed sub-dust change at 49 sat/B.
        let absorbed_mock = MockFulcrum::new();
        let storage2 = Arc::new(MemStorage(Mutex::new(HashMap::new())));
        let mut engine2 = BchWalletEngine::load_or_create(
            TEST_MNEMONIC,
            BchNetwork::Chipnet,
            "bch_max_fee_absorbed_test",
            storage2,
            Arc::new(FixedClock(1_750_000_000)),
        )
        .await
        .unwrap();
        // 1-in 1-out estimate = 192 B -> at 49 sat/B min fee = 9_408, ceiling at 50 sat/B = 9_600.
        // Funding 29_550 - 20_000 target = 9_550 absorbed fee (<= 9_600 ceiling, < 546 change if 2-out).
        absorbed_mock.unspents.lock().unwrap().insert(
            recv0.scripthash.clone(),
            vec![json!({
                "tx_hash": "a6".repeat(32),
                "tx_pos": 0,
                "value": 29_550,
                "height": 879_900
            })],
        );
        engine2.sync(&absorbed_mock).await.unwrap();
        let absorbed = engine2
            .send(&absorbed_mock, &recv0.cashaddr, 20_000, None, None, Some(49))
            .await
            .expect("ECDSA send with absorbed sub-dust change at 49 sat/B must pass fee ceiling");
        assert_eq!(absorbed.change_sats, 0);
        assert_eq!(absorbed.fee_sats, 9_550);

        // 3. Compressed and uncompressed WIF sweeps at MAX_SAFE_FEE_PER_BYTE (50 sat/B) across 20 keys.
        for i in 1..=20u8 {
            let sk = bitcoin::secp256k1::SecretKey::from_slice(&[i; 32]).unwrap();
            let comp_wif = bitcoin::PrivateKey::new(sk, bitcoin::Network::Testnet).to_wif();
            let dec_comp = decode_wif(&comp_wif, BchNetwork::Chipnet).unwrap();
            let sw_mock = MockFulcrum::new();
            sw_mock.unspents.lock().unwrap().insert(
                dec_comp.scripthash.clone(),
                vec![json!({
                    "tx_hash": format!("{i:064x}"),
                    "tx_pos": 0,
                    "value": 100_000,
                    "height": 879_900
                })],
            );
            let res_comp = engine
                .sweep_wif(&sw_mock, &comp_wif, Some(MAX_SAFE_FEE_PER_BYTE))
                .await
                .expect("compressed ECDSA WIF sweep at 50 sat/B must pass fee ceiling");
            assert!(res_comp.size_bytes <= 192);

            let uncomp_wif =
                bitcoin::PrivateKey::new_uncompressed(sk, bitcoin::Network::Testnet).to_wif();
            let dec_uncomp = decode_wif(&uncomp_wif, BchNetwork::Chipnet).unwrap();
            let sw_uncomp = MockFulcrum::new();
            sw_uncomp.unspents.lock().unwrap().insert(
                dec_uncomp.scripthash.clone(),
                vec![json!({
                    "tx_hash": format!("{:064x}", 100u32 + u32::from(i)),
                    "tx_pos": 0,
                    "value": 100_000,
                    "height": 879_900
                })],
            );
            let res_uncomp = engine
                .sweep_wif(&sw_uncomp, &uncomp_wif, Some(MAX_SAFE_FEE_PER_BYTE))
                .await
                .expect("uncompressed ECDSA WIF sweep at 50 sat/B must pass fee ceiling");
            assert!(res_uncomp.size_bytes <= 224);
        }
    }
}
