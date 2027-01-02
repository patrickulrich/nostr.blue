//! Reactive Dioxus global state for the Dual Bitcoin L1 wallet:
//! - Default: Funding Key BIP-84 Native SegWit v0 (`bc1q…`, `OnchainBtcWalletMode::FundingKey`)
//! - Switchable: NIP-BC Nostr-Key BIP-341 Taproot (`bc1p…`, `OnchainBtcWalletMode::NipBc`)
//!
//! Strictly follows Dioxus 0.7 / 0.8 store contracts:
//! - Every field of `BtcOnChainStoreState` is `pub` for `#[derive(Store)]`
//! - Field-granular writes via generated `BtcOnChainStoreStateStoreExt` lenses (`!=` guarded)
//! - `dioxus::core::Runtime::try_current()` guards so unit tests & non-VDOM tasks never panic

use dioxus::prelude::*;
use dioxus_stores::{GlobalStore, Store};
use nostrblue_core::lifecycle::BtcFeeTiers;
use nostrblue_core::stores::ui::settings_store::OnchainBtcWalletMode;
use nostrblue_protocol::CompactSortExt;
use serde::{Deserialize, Serialize};

use super::worker::{
    WireBtcTxDirection, WireFeeRateEstimates, WireWalletMode, WireWorkerStateSnapshot,
};

/// Signer capability string stored in `BtcOnChainStoreState::nipbc_signer_capability`.
pub const CAP_LOCAL_KEY: &str = "local_key";
pub const CAP_EXTERNAL_NIP55: &str = "external_nip55";
pub const CAP_WATCH_ONLY: &str = "watch_only";

/// UI-facing view of a single Bitcoin L1 UTXO across either Funding Key SegWit or NIP-BC Taproot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtcUtxoView {
    pub mode: OnchainBtcWalletMode,
    pub txid: String,
    pub vout: u32,
    pub value_sats: u64,
    pub address: String,
    pub confirmed: bool,
    pub block_height: Option<u64>,
    pub frozen: bool,
    pub label: Option<String>,
    pub locked: bool,
}

impl BtcUtxoView {
    pub fn outpoint(&self) -> String {
        format!("{}:{}", self.txid.to_ascii_lowercase(), self.vout)
    }
}

/// UI-facing view of a Bitcoin L1 transaction (confirmed, mempool, RBF-eligible, or ambiguous).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtcTxView {
    pub txid: String,
    pub mode: OnchainBtcWalletMode,
    /// `"incoming"` | `"outgoing"` | `"self_transfer"`
    pub direction: String,
    pub amount_sats: u64,
    pub fee_sats: u64,
    pub confirmed: bool,
    pub block_height: Option<u64>,
    pub timestamp: Option<u64>,
    pub is_rbf: bool,
    pub ambiguous: bool,
}

/// Reactive global store state for Dual On-Chain Bitcoin (BTC L1).
///
/// Every field is strictly `pub` for Dioxus 0.8 `#[derive(Store)]` compliance.
#[derive(Clone, Debug, PartialEq, Store)]
pub struct BtcOnChainStoreState {
    pub mode: OnchainBtcWalletMode,
    pub initialized: bool,
    pub syncing: bool,
    pub terms_accepted: bool,
    pub funding_key_ready: bool,
    pub funding_confirmed_sats: u64,
    pub funding_unconfirmed_sats: u64,
    pub funding_receive_address: Option<String>,
    pub funding_address_index: u32,
    pub funding_address_spent_warning: bool,
    pub nipbc_confirmed_sats: u64,
    pub nipbc_unconfirmed_sats: u64,
    pub nipbc_address: Option<String>,
    /// `"local_key"` | `"external_nip55"` | `"watch_only"`
    pub nipbc_signer_capability: String,
    pub utxos: Vec<BtcUtxoView>,
    pub tx_history: Vec<BtcTxView>,
    pub fee_tiers: BtcFeeTiers,
    pub tip_height: Option<u64>,
    pub legacy_btc_mnemonics_count: usize,
    pub last_error: Option<String>,
    pub last_sync_at: Option<u64>,
    pub ambiguous_txid: Option<String>,
}

impl Default for BtcOnChainStoreState {
    fn default() -> Self {
        Self {
            mode: OnchainBtcWalletMode::FundingKey,
            initialized: false,
            syncing: false,
            terms_accepted: false,
            funding_key_ready: false,
            funding_confirmed_sats: 0,
            funding_unconfirmed_sats: 0,
            funding_receive_address: None,
            funding_address_index: 0,
            funding_address_spent_warning: false,
            nipbc_confirmed_sats: 0,
            nipbc_unconfirmed_sats: 0,
            nipbc_address: None,
            nipbc_signer_capability: CAP_WATCH_ONLY.to_string(),
            utxos: Vec::new(),
            tx_history: Vec::new(),
            fee_tiers: BtcFeeTiers::default(),
            tip_height: None,
            legacy_btc_mnemonics_count: 0,
            last_error: None,
            last_sync_at: None,
            ambiguous_txid: None,
        }
    }
}

/// Global reactive Dual Bitcoin L1 wallet store (cleared at logout & vault lock).
pub static BTC_ONCHAIN_WALLET: GlobalStore<BtcOnChainStoreState> =
    Global::new(BtcOnChainStoreState::default);

/// Build normalized UTXO views covering both Funding Key SegWit and NIP-BC Taproot sub-wallets.
pub fn build_utxo_views(snapshot: &WireWorkerStateSnapshot) -> Vec<BtcUtxoView> {
    let locked_ops = snapshot.vault.spend_locks.locked_outpoints();
    let mut views = Vec::with_capacity(
        snapshot.vault.funding_utxos.len() + snapshot.vault.nipbc_utxos.len(),
    );

    for u in &snapshot.vault.funding_utxos {
        let key = u.outpoint_key();
        views.push(BtcUtxoView {
            mode: OnchainBtcWalletMode::FundingKey,
            txid: u.txid.to_ascii_lowercase(),
            vout: u.vout,
            value_sats: u.value_sats,
            address: u.address.clone(),
            confirmed: u.confirmed,
            block_height: u.block_height,
            frozen: u.frozen || snapshot.vault.frozen_utxos.contains(&key),
            label: u
                .label
                .clone()
                .or_else(|| snapshot.vault.utxo_labels.get(&key).cloned()),
            locked: locked_ops.contains(&key),
        });
    }

    for u in &snapshot.vault.nipbc_utxos {
        let key = u.outpoint_key();
        views.push(BtcUtxoView {
            mode: OnchainBtcWalletMode::NipBc,
            txid: u.txid.to_ascii_lowercase(),
            vout: u.vout,
            value_sats: u.value_sats,
            address: u.address.clone(),
            confirmed: u.confirmed,
            block_height: u.block_height,
            frozen: u.frozen || snapshot.vault.frozen_utxos.contains(&key),
            label: u
                .label
                .clone()
                .or_else(|| snapshot.vault.utxo_labels.get(&key).cloned()),
            locked: locked_ops.contains(&key),
        });
    }

    views.sort_compact_by(|a, b| {
        b.confirmed
            .cmp(&a.confirmed)
            .then_with(|| b.value_sats.cmp(&a.value_sats))
            .then_with(|| a.txid.cmp(&b.txid))
            .then_with(|| a.vout.cmp(&b.vout))
    });
    views
}

/// Merge vault transaction history with local in-memory broadcast records (which carry RBF flags
/// and ensure outgoing sends appear immediately across both Web Worker and Native backends).
pub fn merge_tx_history_views(
    snapshot: &WireWorkerStateSnapshot,
    local_txs: &[BtcTxView],
    rbf_txids: &std::collections::HashSet<String>,
) -> Vec<BtcTxView> {
    let mut by_key: std::collections::BTreeMap<(String, u8), BtcTxView> =
        std::collections::BTreeMap::new();

    for entry in &snapshot.vault.tx_history {
        let mode: OnchainBtcWalletMode = entry.wallet_mode.into();
        let mode_ord = match mode {
            OnchainBtcWalletMode::FundingKey => 0u8,
            OnchainBtcWalletMode::NipBc => 1u8,
        };
        let norm_txid = entry.txid.trim().to_ascii_lowercase();
        let direction = match entry.direction {
            WireBtcTxDirection::Incoming => "incoming",
            WireBtcTxDirection::Outgoing => "outgoing",
            WireBtcTxDirection::SelfTransfer => "self_transfer",
        }
        .to_string();
        let ambiguous = snapshot
            .vault
            .spend_locks
            .entries
            .get(&norm_txid)
            .is_some_and(|e| e.ambiguous);
        let is_rbf = !entry.confirmed && rbf_txids.contains(&norm_txid);
        by_key.insert(
            (norm_txid.clone(), mode_ord),
            BtcTxView {
                txid: norm_txid,
                mode,
                direction,
                amount_sats: entry.net_sats.unsigned_abs(),
                fee_sats: entry.fee_sats,
                confirmed: entry.confirmed,
                block_height: entry.block_height,
                timestamp: entry.block_time,
                is_rbf,
                ambiguous,
            },
        );
    }

    for local in local_txs {
        let mode_ord = match local.mode {
            OnchainBtcWalletMode::FundingKey => 0u8,
            OnchainBtcWalletMode::NipBc => 1u8,
        };
        let norm_txid = local.txid.trim().to_ascii_lowercase();
        let lock_entry = snapshot.vault.spend_locks.entries.get(&norm_txid);
        let is_ambiguous = lock_entry.is_some_and(|e| e.ambiguous) || local.ambiguous;

        by_key
            .entry((norm_txid.clone(), mode_ord))
            .and_modify(|existing| {
                if !existing.confirmed {
                    existing.is_rbf = existing.is_rbf || local.is_rbf;
                    existing.ambiguous = is_ambiguous;
                }
                if existing.timestamp.is_none() {
                    existing.timestamp = local.timestamp;
                }
            })
            .or_insert_with(|| {
                let mut cloned = local.clone();
                cloned.txid = norm_txid;
                cloned.ambiguous = is_ambiguous;
                cloned
            });
    }

    let mut out: Vec<BtcTxView> = by_key.into_values().collect();
    out.sort_compact_by(|a, b| {
        a.confirmed
            .cmp(&b.confirmed)
            .then_with(|| b.timestamp.unwrap_or(0).cmp(&a.timestamp.unwrap_or(0)))
            .then_with(|| b.block_height.unwrap_or(0).cmp(&a.block_height.unwrap_or(0)))
            .then_with(|| a.txid.cmp(&b.txid))
    });
    out
}

/// Project a worker/native engine snapshot into `BTC_ONCHAIN_WALLET` strictly field-by-field
/// so unchanged fields never trigger downstream component re-renders.
#[allow(clippy::too_many_arguments)]
pub fn project_snapshot_granular(
    snapshot: &WireWorkerStateSnapshot,
    fee_estimates: Option<&WireFeeRateEstimates>,
    signer_capability: &str,
    legacy_btc_mnemonics_count: usize,
    explicit_spent_warning: Option<bool>,
    local_txs: &[BtcTxView],
    rbf_txids: &std::collections::HashSet<String>,
    update_balance_cache: bool,
) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = BTC_ONCHAIN_WALLET.resolve();

    macro_rules! set_if_changed {
        ($lens:ident, $val:expr) => {{
            let next_val = $val;
            let same = *store.$lens().peek() == next_val;
            if !same {
                store.$lens().set(next_val);
            }
        }};
    }

    let fresh_idx = snapshot
        .vault
        .funding_address_book
        .peek_fresh_receive_index();
    let spent_warning = explicit_spent_warning.unwrap_or_else(|| {
        snapshot
            .vault
            .funding_address_book
            .spent_address_indices
            .contains(&(0, fresh_idx))
    });

    let utxos = build_utxo_views(snapshot);
    let tx_history = merge_tx_history_views(snapshot, local_txs, rbf_txids);
    let ambiguous_txid = snapshot
        .vault
        .spend_locks
        .entries
        .values()
        .find(|e| e.ambiguous)
        .map(|e| e.txid.clone())
        .or_else(|| {
            tx_history
                .iter()
                .find(|t| t.ambiguous && !t.confirmed)
                .map(|t| t.txid.clone())
        });

    set_if_changed!(
        initialized,
        snapshot.funding_initialized || snapshot.nipbc_initialized
    );
    set_if_changed!(funding_key_ready, snapshot.funding_initialized);
    set_if_changed!(funding_confirmed_sats, snapshot.funding_confirmed_sats);
    set_if_changed!(funding_unconfirmed_sats, snapshot.funding_unconfirmed_sats);
    set_if_changed!(
        funding_receive_address,
        snapshot.funding_receive_address.clone()
    );
    set_if_changed!(funding_address_index, fresh_idx);
    set_if_changed!(funding_address_spent_warning, spent_warning);
    set_if_changed!(nipbc_confirmed_sats, snapshot.nipbc_confirmed_sats);
    set_if_changed!(nipbc_unconfirmed_sats, snapshot.nipbc_unconfirmed_sats);
    set_if_changed!(nipbc_address, snapshot.nipbc_address.clone());
    set_if_changed!(nipbc_signer_capability, signer_capability.to_string());
    set_if_changed!(utxos, utxos);
    set_if_changed!(tx_history, tx_history);
    if let Some(est) = fee_estimates {
        set_if_changed!(
            fee_tiers,
            BtcFeeTiers {
                slow_sat_vb: est.slow_sat_vb,
                normal_sat_vb: est.normal_sat_vb,
                fast_sat_vb: est.fast_sat_vb,
            }
        );
    }
    let tip = (snapshot.vault.tip_height > 0).then_some(snapshot.vault.tip_height);
    set_if_changed!(tip_height, tip);
    set_if_changed!(legacy_btc_mnemonics_count, legacy_btc_mnemonics_count);
    set_if_changed!(last_sync_at, snapshot.vault.last_sync_secs);
    set_if_changed!(ambiguous_txid, ambiguous_txid);

    if update_balance_cache {
        if snapshot.funding_initialized {
            let funding_total = snapshot
                .funding_confirmed_sats
                .saturating_add(snapshot.funding_unconfirmed_sats);
            nostrblue_core::stores::wallet_balance_cache::update_btc_onchain_funding_sats(
                funding_total,
            );
        }
        if snapshot.nipbc_initialized {
            let nipbc_total = snapshot
                .nipbc_confirmed_sats
                .saturating_add(snapshot.nipbc_unconfirmed_sats);
            nostrblue_core::stores::wallet_balance_cache::update_btc_onchain_nipbc_sats(
                nipbc_total,
            );
        }
    }
}

/// Reset all reactive Dual Bitcoin L1 signals on logout or vault lock.
pub fn reset_btc_signals() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    *BTC_ONCHAIN_WALLET.resolve().write() = BtcOnChainStoreState::default();
}

impl From<WireWalletMode> for OnchainBtcWalletMode {
    fn from(value: WireWalletMode) -> Self {
        match value {
            WireWalletMode::FundingKeySegwit => Self::FundingKey,
            WireWalletMode::NipBcTaproot => Self::NipBc,
        }
    }
}

impl From<OnchainBtcWalletMode> for WireWalletMode {
    fn from(value: OnchainBtcWalletMode) -> Self {
        match value {
            OnchainBtcWalletMode::FundingKey => Self::FundingKeySegwit,
            OnchainBtcWalletMode::NipBc => Self::NipBcTaproot,
        }
    }
}
