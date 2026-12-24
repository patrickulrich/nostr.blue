//! Reactive Dioxus 0.7 global state for the Scruple (`XSL`) dual-layer wallet
//! (SIP-0002 Post-Quantum Federated eCash + L1 On-Chain HD/Electrum + Scruple Tips).

use std::collections::BTreeMap;

use dioxus::prelude::*;
use dioxus_stores::{GlobalStore, Store};
use nostrblue_protocol::scruple_tips::{
    ScrupleTipConfig, DEFAULT_SCRUPLE_ELECTRUM_URL,
};
use nostrblue_scruple::ecash::{EcashTxRecord, FederationBalance};
use nostrblue_scruple::onchain::{
    AddressHistoryEntry, DoubleSpendProofSummary, SpendableUtxo,
};
use nostrblue_scruple::onchain::state::PendingBroadcastTx;
use serde::{Deserialize, Serialize};

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};

/// Current lifecycle state of the active account's Scruple wallet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ScrupleWalletStatus {
    #[default]
    Uninitialized,
    Loading,
    /// Active account has a legacy 12-word Funds Recovery Phrase and must either
    /// upgrade to 24 words or opt into a standalone 24-word Scruple phrase.
    Needs24WordUpgrade,
    Ready,
    Error(String),
}

/// Synced non-secret Scruple wallet preferences stored encrypted inside `UserPrefsBlob` (kind 30078).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScruplePrefsData {
    /// Opt-in: auto-initialize Scruple wallet & background tip claimer after login.
    pub auto_load: bool,
    /// Preferred `scruple-electrum` HTTP JSON-RPC endpoint URL.
    pub electrum_url: String,
    /// Preferred default federation ID hex for sending/tipping when multiple are joined.
    pub default_federation_id: Option<String>,
    /// Optional per-federation CORS proxy prefix URL (Web WASM workaround for mints without CORS).
    pub cors_proxies: BTreeMap<String, String>,
    /// Optional custom per-federation eCash soft balance cap in grains (`None` = SIP-0002 default).
    pub soft_balance_cap_grains: Option<u64>,
    /// Preferred Nostr relays advertised in `kind:10022` for incoming `kind:9322` tips.
    pub tip_relays: Vec<String>,
    /// Historical rotated SQIsign pubkeys (`pubkey_prev`) kept in `kind:10022`.
    pub prev_tip_pks: Vec<String>,
    /// Whether `kind:10022` receiving is enabled.
    pub tips_enabled: bool,
    /// Whether incoming `kind:9322` tips should automatically swap-on-receipt when online.
    pub tips_auto_claim: bool,
}

impl Default for ScruplePrefsData {
    fn default() -> Self {
        Self {
            auto_load: false,
            electrum_url: DEFAULT_SCRUPLE_ELECTRUM_URL.to_string(),
            default_federation_id: None,
            cors_proxies: BTreeMap::new(),
            soft_balance_cap_grains: None,
            tip_relays: Vec::new(),
            prev_tip_pks: Vec::new(),
            tips_enabled: true,
            tips_auto_claim: true,
        }
    }
}

/// Claim lifecycle status for an incoming `kind:9322` Scruple Tip.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PendingTipStatus {
    Pending,
    Claiming,
    Claimed,
    Failed(String),
}

/// Incoming `kind:9322` Scruple Tip tracked in the wallet UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingScrupleTip {
    pub event_id: String,
    pub sender_pubkey: String,
    pub fed_id: String,
    pub amount_grains: u64,
    pub comment: String,
    pub raw_token: String,
    pub commitment_hex: String,
    pub target_event_id: Option<String>,
    pub created_at: u64,
    pub status: PendingTipStatus,
}

/// Fine-grained reactive store backing `/scruplewallet`, payment rails, and `ZapModal`.
#[derive(Clone, Debug, Default, PartialEq, Store)]
pub struct ScrupleWalletStore {
    pub status: ScrupleWalletStatus,
    pub terms_accepted: Option<bool>,
    pub ecash_balance_grains: u64,
    pub ecash_pending_grains: u64,
    pub onchain_spendable_grains: u64,
    pub onchain_immature_grains: u64,
    pub onchain_frozen_grains: u64,
    pub onchain_pending_out_grains: u64,
    pub federations: Vec<FederationBalance>,
    pub current_l1_address: Option<String>,
    pub l1_utxos: Vec<SpendableUtxo>,
    pub l1_frozen_outpoints: Vec<String>,
    pub l1_pending_txs: Vec<PendingBroadcastTx>,
    pub l1_dsproofs: Vec<DoubleSpendProofSummary>,
    pub l1_chain_height: u64,
    pub l1_history: Vec<AddressHistoryEntry>,
    pub ecash_history: Vec<EcashTxRecord>,
    pub tip_sqisign_pk: Option<String>,
    pub my_tip_config: Option<ScrupleTipConfig>,
    pub pending_tips: Vec<PendingScrupleTip>,
    pub active_operation: Option<String>,
    pub proving_in_progress: bool,
    pub cors_warning: Option<String>,
    pub last_error: Option<String>,
    pub last_sync_secs: u64,
    pub prefs: ScruplePrefsData,
}

impl ScrupleWalletStore {
    pub fn total_balance_grains(&self) -> u64 {
        self.ecash_balance_grains
            .saturating_add(self.onchain_spendable_grains)
            .saturating_add(self.onchain_immature_grains)
    }
}

/// Primary fine-grained global store for the active account's Scruple wallet.
pub static SCRUPLE_WALLET: GlobalStore<ScrupleWalletStore> =
    Global::new(ScrupleWalletStore::default);

/// O(1) per-pubkey LRU cache of users' `kind:10022` Scruple Tip Configurations.
pub static SCRUPLE_TIP_CONFIG_CACHE: GlobalEntityStore<String, ScrupleTipConfig> =
    Global::new(|| EntityMap::new(500));

/// Federation-verified note commitments (`cm`) from Scruple tips that were either
/// minted locally by this wallet or verified/claimed against the federation.
/// Used by feed/notification aggregation to fail closed against forged `kind:9322`
/// events carrying fabricated `scashA...` tokens.
static VERIFIED_TIP_COMMITMENTS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashSet<[u8; 32]>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

/// Record one or more federation-verified Scruple tip note commitments.
pub fn record_verified_tip_commitments(commitments: &[[u8; 32]]) {
    let mut guard = VERIFIED_TIP_COMMITMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for &cm in commitments {
        if guard.len() >= 4096 {
            guard.clear();
        }
        guard.insert(cm);
    }
}

/// Whether `cm` has passed federation verification (minted or claimed/confirmed).
pub fn is_tip_commitment_verified(cm: &[u8; 32]) -> bool {
    VERIFIED_TIP_COMMITMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(cm)
}

/// Clear all account-scoped reactive Scruple state (called from `account_reset::reset_account_signals`).
pub fn reset_scruple_signals() {
    SCRUPLE_WALLET.resolve().set(ScrupleWalletStore::default());
    SCRUPLE_TIP_CONFIG_CACHE.resolve().clear_entries();
    VERIFIED_TIP_COMMITMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Evict least-recently-used entries from `SCRUPLE_TIP_CONFIG_CACHE` under memory pressure.
pub fn trim_tip_config_cache(max_entries: usize) {
    if max_entries == 0 {
        SCRUPLE_TIP_CONFIG_CACHE.resolve().clear_entries();
    } else {
        let _ = SCRUPLE_TIP_CONFIG_CACHE.resolve().trim_lru(max_entries);
    }
}

/// Untracked read of a cached `kind:10022` tip config.
pub fn peek_tip_config(pubkey_hex: &str) -> Option<ScrupleTipConfig> {
    let norm = pubkey_hex.trim().to_ascii_lowercase();
    SCRUPLE_TIP_CONFIG_CACHE.resolve().peek_entry(&norm)
}

/// Insert/update a user's `kind:10022` tip config into the O(1) cache.
pub fn cache_tip_config(config: ScrupleTipConfig) {
    let key = config.nostr_pubkey.trim().to_ascii_lowercase();
    SCRUPLE_TIP_CONFIG_CACHE.resolve().insert_entry(key, config);
}
