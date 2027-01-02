//! Reactive Dioxus 0.7 global state for the Bitcoin Cash (`/bchwallet`) wallet,
//! recipient CashAddr O(1) lookup cache, and synced preferences.
//!
//! Strictly follows Dioxus 0.7 performance & borrow contracts:
//! - Field-granular writes via generated `BchWalletStoreStoreExt` lenses (`!=` guarded)
//! - O(1) per-pubkey reactive cache via `GlobalEntityStore<String, BchRecipientInfo>`
//! - `Runtime::try_current()` guards so unit tests & non-VDOM tasks never panic

use std::collections::BTreeMap;

use dioxus::prelude::*;
use dioxus_stores::{GlobalStore, Store};
use nostrblue_protocol::bch_types::{
    BchDsProof, BchHistoryEntry, BchProjectedSnapshot, PendingBroadcastBchTx, SpendableUtxo,
    StrandedTipReceipt, CURATED_FULCRUM_MAINNET_SERVERS,
};
use serde::{Deserialize, Serialize};

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};

/// Current lifecycle state of the active account's Bitcoin Cash wallet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BchWalletStatus {
    #[default]
    Uninitialized,
    Loading,
    /// Active account has no Unified BIP-39 Funding Key configured yet.
    NeedsFundingKey,
    Ready,
    Error(String),
}

/// Live connectivity mode of the Fulcrum Electrum Cash WSS connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BchTransportMode {
    LiveWebSocket,
    LiveWebSocketTor,
    Connecting,
    #[default]
    Offline,
}

/// User-preferred Bitcoin Cash display denomination.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BchDisplayUnit {
    #[default]
    Bch,
    Sats,
}

/// Synced non-secret Bitcoin Cash wallet preferences persisted inside `UserPrefsBlob` (kind 30078).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BchPrefsData {
    /// Opt-in: auto-initialize `/bchwallet` & Fulcrum WSS after login.
    pub auto_load: bool,
    /// Optional user-specified custom Fulcrum WSS server URL (`wss://host:50004`).
    pub custom_server_url: Option<String>,
    /// Preferred balance display unit (`Bch` or `Sats`).
    pub display_unit: BchDisplayUnit,
    /// Ecosystem legacy interop writes (default ON, toggleable):
    /// - Publishes `kind:30078` (`d = "bchnostr/bch-address"`) & merges `kind:0.bch_address`
    /// - Dual-writes best-effort legacy `kind:9735` `#bch-tip` alongside canonical `kind:9323`
    pub legacy_interop_writes: bool,
    /// Attach 26-byte `"NBT1"` `OP_RETURN` context binding to outgoing BCH tips (default ON).
    pub include_op_return_binding: bool,
    /// Last CashAddr published to Nostr relays (prevents redundant republishes).
    pub last_published_address: Option<String>,
    /// Event ID of a legacy `d = "bchnostr/tip-wallet"` backup already swept, tombstoned, or dismissed.
    pub dismissed_legacy_wallet_event_id: Option<String>,
    /// Count of archived legacy Funding Keys the user dismissed after confirming empty.
    pub dismissed_legacy_mnemonics_count: usize,
    /// Opt-in: sign outgoing P2PKH BCH transactions using 65-byte BCH 2019-05-15 Schnorr signatures
    /// (default OFF; ECDSA remains default).
    pub use_schnorr_signatures: bool,
}

impl Default for BchPrefsData {
    fn default() -> Self {
        Self {
            auto_load: false,
            custom_server_url: None,
            display_unit: BchDisplayUnit::Bch,
            legacy_interop_writes: true,
            include_op_return_binding: true,
            last_published_address: None,
            dismissed_legacy_wallet_event_id: None,
            dismissed_legacy_mnemonics_count: 0,
            use_schnorr_signatures: false,
        }
    }
}

/// Cached recipient Bitcoin Cash discovery result keyed by lowercase 64-hex pubkey.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BchRecipientInfo {
    pub pubkey: String,
    /// Normalized mainnet CashAddrs in precedence order (`kind:10133` > `kind:30078` > `kind:0`).
    pub addresses: Vec<String>,
    pub has_nip_a3: bool,
    pub has_legacy_30078: bool,
    pub has_kind0: bool,
    pub updated_at: u64,
}

impl BchRecipientInfo {
    pub fn primary_address(&self) -> Option<&str> {
        self.addresses.first().map(String::as_str)
    }
}

/// Reactive Dioxus 0.7 Store holding the active account's projected BCH wallet state.
#[derive(Clone, Debug, PartialEq, Store)]
pub struct BchWalletStore {
    pub status: BchWalletStatus,
    pub terms_accepted: Option<bool>,
    pub transport_mode: BchTransportMode,
    pub active_server: String,
    pub active_operation: Option<String>,
    pub confirmed_spendable_sats: u64,
    pub unconfirmed_spendable_sats: u64,
    pub spendable_sats: u64,
    pub frozen_sats: u64,
    pub cashtokens_quarantined_sats: u64,
    pub cashtokens_utxo_count: usize,
    pub pending_outgoing_sats: u64,
    pub total_sats: u64,
    pub utxo_count: usize,
    pub needs_consolidation_hint: bool,
    pub chain_tip: u64,
    pub header_sync_height: u64,
    pub header_sync_target: u64,
    pub header_sync_verified: bool,
    pub fee_rate_sat_per_byte: u64,
    pub last_sync_secs: u64,
    pub current_receive_address: Option<String>,
    pub published_tip_address: Option<String>,
    pub all_external_addresses: Vec<String>,
    pub xpub: Option<String>,
    pub utxos: Vec<SpendableUtxo>,
    pub frozen_outpoints: Vec<String>,
    pub pending_spent_outpoints: Vec<String>,
    pub utxo_labels: BTreeMap<String, String>,
    pub history: Vec<BchHistoryEntry>,
    pub pending_outgoing: Vec<PendingBroadcastBchTx>,
    pub dsproofs: Vec<BchDsProof>,
    pub stranded_receipts: Vec<StrandedTipReceipt>,
    pub legacy_bch_mnemonics_count: usize,
    pub has_legacy_tip_wallet_backup: bool,
    pub legacy_tip_wallet_event_id: Option<String>,
    pub prefs: BchPrefsData,
    pub last_error: Option<String>,
}

impl Default for BchWalletStore {
    fn default() -> Self {
        Self {
            status: BchWalletStatus::Uninitialized,
            terms_accepted: None,
            transport_mode: BchTransportMode::Offline,
            active_server: CURATED_FULCRUM_MAINNET_SERVERS[0].to_string(),
            active_operation: None,
            confirmed_spendable_sats: 0,
            unconfirmed_spendable_sats: 0,
            spendable_sats: 0,
            frozen_sats: 0,
            cashtokens_quarantined_sats: 0,
            cashtokens_utxo_count: 0,
            pending_outgoing_sats: 0,
            total_sats: 0,
            utxo_count: 0,
            needs_consolidation_hint: false,
            chain_tip: 0,
            header_sync_height: 0,
            header_sync_target: 0,
            header_sync_verified: false,
            fee_rate_sat_per_byte: 1,
            last_sync_secs: 0,
            current_receive_address: None,
            published_tip_address: None,
            all_external_addresses: Vec::new(),
            xpub: None,
            utxos: Vec::new(),
            frozen_outpoints: Vec::new(),
            pending_spent_outpoints: Vec::new(),
            utxo_labels: BTreeMap::new(),
            history: Vec::new(),
            pending_outgoing: Vec::new(),
            dsproofs: Vec::new(),
            stranded_receipts: Vec::new(),
            legacy_bch_mnemonics_count: 0,
            has_legacy_tip_wallet_backup: false,
            legacy_tip_wallet_event_id: None,
            prefs: BchPrefsData::default(),
            last_error: None,
        }
    }
}

/// Global reactive BCH wallet store (registered in `account_reset::CLEARED_AT_LOGOUT`).
pub static BCH_WALLET: GlobalStore<BchWalletStore> = Global::new(BchWalletStore::default);

/// O(1) per-pubkey reactive cache of discovered recipient CashAddrs
/// (registered in `account_reset::CLEARED_AT_LOGOUT`).
pub static BCH_ADDRESS_CACHE: GlobalEntityStore<String, BchRecipientInfo> =
    Global::new(|| EntityMap::new(500));

/// Project an encrypted engine snapshot into `BCH_WALLET` strictly field-by-field so
/// unchanged fields never trigger downstream component re-renders.
pub fn project_snapshot_granular(snapshot: &BchProjectedSnapshot, legacy_mnemonics_count: usize) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let bal = &snapshot.balance;
    let store = BCH_WALLET.resolve();

    macro_rules! set_if_changed {
        ($lens:ident, $val:expr) => {{
            let next_val = $val;
            let same = *store.$lens().peek() == next_val;
            if !same {
                store.$lens().set(next_val);
            }
        }};
    }

    set_if_changed!(active_server, snapshot.server_url.clone());
    set_if_changed!(confirmed_spendable_sats, bal.confirmed_spendable_sats);
    set_if_changed!(unconfirmed_spendable_sats, bal.unconfirmed_spendable_sats);
    set_if_changed!(spendable_sats, bal.spendable_sats);
    nostrblue_core::stores::wallet_balance_cache::update_bch_sats(bal.spendable_sats);
    set_if_changed!(frozen_sats, bal.frozen_sats);
    set_if_changed!(cashtokens_quarantined_sats, bal.cashtokens_quarantined_sats);
    set_if_changed!(cashtokens_utxo_count, bal.cashtokens_utxo_count);
    set_if_changed!(pending_outgoing_sats, bal.pending_outgoing_sats);
    set_if_changed!(total_sats, bal.total_sats);
    set_if_changed!(utxo_count, bal.utxo_count);
    set_if_changed!(needs_consolidation_hint, bal.needs_consolidation_hint);
    set_if_changed!(chain_tip, snapshot.chain_tip);
    set_if_changed!(fee_rate_sat_per_byte, snapshot.fee_rate_sat_per_byte);
    set_if_changed!(last_sync_secs, snapshot.last_sync_secs);
    set_if_changed!(
        current_receive_address,
        snapshot.current_receive_address.clone()
    );
    set_if_changed!(published_tip_address, snapshot.published_tip_address.clone());
    set_if_changed!(
        all_external_addresses,
        snapshot.all_external_addresses.clone()
    );
    set_if_changed!(xpub, snapshot.xpub.clone());
    set_if_changed!(utxos, snapshot.utxos.clone());
    set_if_changed!(frozen_outpoints, snapshot.frozen_outpoints.clone());
    set_if_changed!(
        pending_spent_outpoints,
        snapshot.pending_spent_outpoints.clone()
    );
    set_if_changed!(utxo_labels, snapshot.utxo_labels.clone());
    set_if_changed!(history, snapshot.history.clone());
    set_if_changed!(pending_outgoing, snapshot.pending_outgoing.clone());
    set_if_changed!(dsproofs, snapshot.dsproofs.clone());
    set_if_changed!(stranded_receipts, snapshot.stranded_receipts.clone());
    set_if_changed!(legacy_bch_mnemonics_count, legacy_mnemonics_count);
}

/// Insert or update a recipient CashAddr lookup entry in O(1) reactive `BCH_ADDRESS_CACHE`.
pub fn cache_recipient_info(info: BchRecipientInfo) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let key = info.pubkey.trim().to_ascii_lowercase();
    BCH_ADDRESS_CACHE.resolve().insert_entry(key, info);
}

/// Non-reactive peek of a recipient's cached CashAddr discovery info.
pub fn peek_recipient_info(pubkey_hex: &str) -> Option<BchRecipientInfo> {
    dioxus::core::Runtime::try_current()?;
    let key = pubkey_hex.trim().to_ascii_lowercase();
    BCH_ADDRESS_CACHE.resolve().peek_entry(&key)
}

/// Reactive O(1) tracked read of a recipient's cached CashAddr discovery info.
pub fn get_recipient_info_tracked(pubkey_hex: &str) -> Option<BchRecipientInfo> {
    dioxus::core::Runtime::try_current()?;
    let key = pubkey_hex.trim().to_ascii_lowercase();
    BCH_ADDRESS_CACHE.resolve().get_tracked(&key)
}

/// Evict cached recipient CashAddr entries during memory pressure trimming.
pub fn trim_address_cache(max_entries: usize) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    if max_entries == 0 {
        BCH_ADDRESS_CACHE.resolve().clear_entries();
    } else {
        let _ = BCH_ADDRESS_CACHE.resolve().trim_lru(max_entries);
    }
}

/// Reset all reactive BCH signals and caches cleanly on logout or account switch.
pub fn reset_bch_signals() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    *BCH_WALLET.resolve().write() = BchWalletStore::default();
    BCH_ADDRESS_CACHE.resolve().clear_entries();
}
