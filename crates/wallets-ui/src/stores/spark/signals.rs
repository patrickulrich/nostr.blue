//! Reactive Dioxus 0.7 global state for the self-custodial Spark Bitcoin
//! Lightning (`/sparkwallet`) wallet and synced non-secret preferences.
//!
//! Strictly follows Dioxus 0.7 performance & borrow contracts:
//! - Field-granular writes via generated `SparkWalletStoreStoreExt` lenses (`!=` guarded)
//! - `Runtime::try_current()` guards so unit tests & non-VDOM tasks never panic
//! - Registered in `src/stores/account_reset.rs` (`CLEARED_AT_LOGOUT`)

use dioxus::prelude::*;
use dioxus_stores::{GlobalStore, Store};
use nostrblue_spark::{
    SparkLightningAddress, SparkPaymentRow, SparkTokenHolding, SparkUnclaimedDeposit,
    SparkWalletSnapshot,
};
use serde::{Deserialize, Serialize};

/// Current lifecycle state of the active account's Spark Bitcoin Lightning wallet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SparkWalletStatus {
    #[default]
    Uninitialized,
    Loading,
    /// Active account has neither a Unified Funding Key nor an imported Spark key.
    NeedsKey,
    /// Mainnet build lacks a build-time or device-local Breez API key.
    NeedsApiKey,
    Ready,
    Error(String),
}

/// Which BIP-39 recovery phrase currently drives the active Spark wallet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SparkKeySource {
    /// Derived from `nostr.blue`'s Unified 24-word (or legacy 12-word) Funding Key.
    #[default]
    UnifiedFundingKey,
    /// User-imported standalone 12- or 24-word BIP-39 phrase ("Import Your Own Key").
    StandaloneImported,
}

/// Synced non-secret Spark wallet preferences persisted inside `UserPrefsBlob` (`kind:30078`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SparkPrefsData {
    /// Auto-initialize `/sparkwallet` after login when a Spark key is configured.
    pub auto_load: bool,
    /// Selected key source (`UnifiedFundingKey` by default; `StandaloneImported` if user imported a key).
    pub key_source: SparkKeySource,
    /// Optional custom LNURL domain override (default `None` → Breez `breez.tips`).
    pub custom_lnurl_domain: Option<String>,
    /// Spark private mode (hides public identity from global explorers; default `true`).
    pub private_mode: bool,
    /// Last Lightning Address published to Nostr (`kind:0` `lud16` + NIP-A3 `kind:10133`).
    pub last_published_lud16: Option<String>,
    /// User acknowledged their 24-word / standalone recovery phrase backup.
    pub seed_backup_acked: bool,
}

impl Default for SparkPrefsData {
    fn default() -> Self {
        Self {
            auto_load: false,
            key_source: SparkKeySource::UnifiedFundingKey,
            custom_lnurl_domain: None,
            private_mode: true,
            last_published_lud16: None,
            seed_backup_acked: false,
        }
    }
}

/// Reactive Dioxus 0.7 Store holding the active account's projected Spark wallet state.
#[derive(Clone, Debug, PartialEq, Store)]
pub struct SparkWalletStore {
    pub status: SparkWalletStatus,
    pub terms_accepted: Option<bool>,
    pub active_operation: Option<String>,
    pub balance_sats: u64,
    pub recoverable_funds_sats: u64,
    pub identity_pubkey: Option<String>,
    pub spark_address: Option<String>,
    pub lightning_address: Option<SparkLightningAddress>,
    pub tokens: Vec<SparkTokenHolding>,
    pub payments: Vec<SparkPaymentRow>,
    pub unclaimed_deposits: Vec<SparkUnclaimedDeposit>,
    pub private_mode_enabled: bool,
    pub last_synced_at: Option<u64>,
    pub last_sync_error: Option<String>,
    pub optimization_status: Option<String>,
    pub optimization_running: bool,
    pub key_source: SparkKeySource,
    pub has_standalone_key: bool,
    pub legacy_spark_mnemonics_count: usize,
    pub has_nip78_backup: bool,
    pub has_api_key_override: bool,
    pub prefs: SparkPrefsData,
    pub last_error: Option<String>,
}

impl Default for SparkWalletStore {
    fn default() -> Self {
        Self {
            status: SparkWalletStatus::Uninitialized,
            terms_accepted: None,
            active_operation: None,
            balance_sats: 0,
            recoverable_funds_sats: 0,
            identity_pubkey: None,
            spark_address: None,
            lightning_address: None,
            tokens: Vec::new(),
            payments: Vec::new(),
            unclaimed_deposits: Vec::new(),
            private_mode_enabled: true,
            last_synced_at: None,
            last_sync_error: None,
            optimization_status: None,
            optimization_running: false,
            key_source: SparkKeySource::UnifiedFundingKey,
            has_standalone_key: false,
            legacy_spark_mnemonics_count: 0,
            has_nip78_backup: false,
            has_api_key_override: false,
            prefs: SparkPrefsData::default(),
            last_error: None,
        }
    }
}

/// Global reactive Spark wallet store (registered in `account_reset::CLEARED_AT_LOGOUT`).
pub static SPARK_WALLET: GlobalStore<SparkWalletStore> = Global::new(SparkWalletStore::default);

/// Project an engine snapshot into `SPARK_WALLET` strictly field-by-field so
/// unchanged fields never trigger downstream component re-renders.
pub fn project_snapshot_granular(
    snapshot: &SparkWalletSnapshot,
    key_source: SparkKeySource,
    has_standalone_key: bool,
    legacy_spark_mnemonics_count: usize,
    has_api_key_override: bool,
) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = SPARK_WALLET.resolve();

    macro_rules! set_if_changed {
        ($lens:ident, $val:expr) => {{
            let next_val = $val;
            let same = *store.$lens().peek() == next_val;
            if !same {
                store.$lens().set(next_val);
            }
        }};
    }

    set_if_changed!(balance_sats, snapshot.balance_sats);
    nostrblue_core::stores::wallet_balance_cache::update_spark_sats(snapshot.balance_sats);
    set_if_changed!(recoverable_funds_sats, snapshot.recoverable_funds_sats);
    set_if_changed!(identity_pubkey, Some(snapshot.identity_pubkey.clone()));
    set_if_changed!(spark_address, snapshot.spark_address.clone());
    set_if_changed!(lightning_address, snapshot.lightning_address.clone());
    set_if_changed!(tokens, snapshot.tokens.clone());
    set_if_changed!(payments, snapshot.payments.clone());
    set_if_changed!(unclaimed_deposits, snapshot.unclaimed_deposits.clone());
    set_if_changed!(private_mode_enabled, snapshot.private_mode_enabled);
    set_if_changed!(last_synced_at, snapshot.last_synced_at);
    set_if_changed!(last_sync_error, snapshot.last_sync_error.clone());
    set_if_changed!(key_source, key_source);
    set_if_changed!(has_standalone_key, has_standalone_key);
    set_if_changed!(legacy_spark_mnemonics_count, legacy_spark_mnemonics_count);
    set_if_changed!(has_api_key_override, has_api_key_override);
}

/// Reset all reactive Spark wallet display fields while preserving synced preferences
/// and terms acceptance (used when disconnecting or switching keys mid-session).
pub fn clear_connected_display_state() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = SPARK_WALLET.resolve();
    store.balance_sats().set(0);
    store.recoverable_funds_sats().set(0);
    store.identity_pubkey().set(None);
    store.spark_address().set(None);
    store.lightning_address().set(None);
    store.tokens().set(Vec::new());
    store.payments().set(Vec::new());
    store.unclaimed_deposits().set(Vec::new());
    store.last_synced_at().set(None);
    store.last_sync_error().set(None);
    store.optimization_status().set(None);
    store.optimization_running().set(false);
    store.last_error().set(None);
}

/// Reset every reactive Spark signal cleanly on logout or account switch.
pub fn reset_spark_signals() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    *SPARK_WALLET.resolve().write() = SparkWalletStore::default();
}
