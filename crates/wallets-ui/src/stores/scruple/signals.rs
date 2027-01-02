//! Reactive Dioxus 0.7 global state for the Scruple (`XSL`) dual-layer wallet
//! (SIP-0002 Post-Quantum Federated eCash + L1 On-Chain HD/Electrum + Scruple Tips).

use std::collections::BTreeMap;

use dioxus::prelude::*;
use dioxus_stores::{GlobalStore, Store};
use nostrblue_protocol::scruple_tips::{
    ScrupleTipConfig, DEFAULT_SCRUPLE_ELECTRUM_URL,
};
use nostrblue_protocol::scruple_types::{
    AddressHistoryEntry, DoubleSpendProofSummary, EcashTxRecord, FederationBalance,
    FeeRatePresets, HtlcHashAlgorithm, HtlcInvoiceSummary, MeltState, MintQuoteState,
    MultisigVaultSummary, OutgoingTokenStatus, PendingBroadcastTx, ScrupleCompartmentMeta,
    ScrupleCompartmentRef, SpendableUtxo,
};
use serde::{Deserialize, Serialize};

use super::pending_monitor::BlockedMintQuoteEntry;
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

/// Live connectivity mode of the `scruple-electrum` transport layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElectrumTransportMode {
    LiveWebSocket,
    LiveWebSocketTor,
    #[default]
    HttpPolling,
    ProxiedHttpPolling,
    Offline,
}

/// User-preferred Scruple balance display unit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrupleDisplayUnit {
    #[default]
    Xsl,
    Grains,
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
    /// Optional global default HTTPS CORS proxy prefix (strictly `wasm32`-only; ignored on native).
    #[serde(default)]
    pub default_cors_proxy_url: Option<String>,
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
    /// Set when the user explicitly leaves the default mainnet federation so startup
    /// does not forcibly re-join it.
    pub default_mint_dismissed: bool,
    /// Preferred balance display unit (`Xsl` or `Grains`).
    pub display_unit: ScrupleDisplayUnit,
    /// Digest of the last published `kind:10022` configuration to avoid redundant republishes.
    pub last_published_tip_config_sig: Option<String>,
    /// Last Scruple L1 address (`xsl1p…`) published via NIP-A3 (`kind:10133`).
    #[serde(default)]
    pub last_published_l1_payto_address: Option<String>,
    /// Monotonic cross-device HD note counter high-water marks keyed by `"{fed_id_hex}:{tree_id}"`.
    #[serde(default)]
    pub ecash_counter_hwm: BTreeMap<String, u32>,
    /// Monotonic cross-device mint-claim SQIsign HD counter high-water marks keyed by `"{fed_id_hex}"`.
    #[serde(default)]
    pub mint_claim_counter_hwm: BTreeMap<String, u32>,
    /// Monotonic cross-device L1 HD receive index high-water mark (even).
    #[serde(default)]
    pub l1_next_receive_hwm: u32,
    /// Monotonic cross-device L1 HD change index high-water mark (odd).
    #[serde(default)]
    pub l1_next_change_hwm: u32,
    /// Secret-free labels/fingerprints for SIP-0003 derived child slots (`index >= 1`).
    /// Never stores raw `xslsubA...` tokens or imported sub-seed secrets.
    #[serde(default)]
    pub derived_compartments: Vec<ScrupleCompartmentMeta>,
}

impl Default for ScruplePrefsData {
    fn default() -> Self {
        Self {
            auto_load: false,
            electrum_url: DEFAULT_SCRUPLE_ELECTRUM_URL.to_string(),
            default_federation_id: None,
            default_cors_proxy_url: None,
            cors_proxies: BTreeMap::new(),
            soft_balance_cap_grains: None,
            tip_relays: Vec::new(),
            prev_tip_pks: Vec::new(),
            tips_enabled: true,
            tips_auto_claim: true,
            default_mint_dismissed: false,
            display_unit: ScrupleDisplayUnit::Xsl,
            last_published_tip_config_sig: None,
            last_published_l1_payto_address: None,
            ecash_counter_hwm: BTreeMap::new(),
            mint_claim_counter_hwm: BTreeMap::new(),
            l1_next_receive_hwm: 0,
            l1_next_change_hwm: 1,
            derived_compartments: Vec::new(),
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

/// Pending L1 -> eCash deposit quote projected into `/scruplewallet`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingMintQuoteSummary {
    pub quote_id: String,
    pub fed_id: String,
    pub deposit_address: String,
    pub amount_grains: u64,
    pub credited_grains: u64,
    pub state: MintQuoteState,
    pub confirmations: u64,
    pub required_confirmations: u64,
    pub l1_txid: Option<String>,
    pub expiry_unix: u64,
    pub monitor_until_unix: u64,
    pub created_at: u64,
    pub blocked_failure: Option<BlockedMintQuoteEntry>,
    pub locally_paid_txid: Option<String>,
    pub dismissed_unpaid: bool,
}

impl PendingMintQuoteSummary {
    /// Whether L1 funds are known to be in flight for this deposit quote.
    /// Unfunded `Unpaid` quotes are never counted toward the user's balance.
    pub fn is_funded_in_flight(&self) -> bool {
        matches!(
            self.state,
            MintQuoteState::SeenMempool | MintQuoteState::Paid
        ) || (self.state == MintQuoteState::Unpaid && self.locally_paid_txid.is_some())
    }

    pub fn effective_grains(&self) -> u64 {
        if self.credited_grains > 0 {
            self.credited_grains
        } else {
            self.amount_grains
        }
    }
}

/// Pending eCash -> L1 withdrawal quote projected into `/scruplewallet`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingMeltSummary {
    pub quote_id: String,
    pub fed_id: String,
    pub target_address: String,
    pub amount_grains: u64,
    pub fee_reserve_grains: u64,
    pub state: MeltState,
    pub submitted: bool,
    pub l1_txid: Option<String>,
    pub created_at: u64,
}

/// Pending write-ahead send/migration/consolidation operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSendSummary {
    pub request_id: String,
    pub fed_id: String,
    pub amount_grains: u64,
    pub fee_grains: u64,
    pub memo: String,
    pub is_migration: bool,
    pub is_consolidation: bool,
}

/// Metadata-only projection of a locally created outgoing bearer or HTLC `scashA...` token.
/// Raw token secrets stay inside the encrypted engine and are retrieved on demand
/// via `get_outgoing_token_secret(id)` for Copy / QR display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingTokenSummary {
    pub id: String,
    pub fed_id: String,
    pub amount_grains: u64,
    pub fee_grains: u64,
    pub memo: String,
    pub created_at: u64,
    pub status: OutgoingTokenStatus,
    #[serde(default)]
    pub has_lock_descriptor: bool,
    #[serde(default)]
    pub htlc_hash_alg: Option<HtlcHashAlgorithm>,
    #[serde(default)]
    pub locktime: Option<u64>,
    #[serde(default)]
    pub htlc_digest_hex: Option<String>,
}

/// Maximum sendable and withdrawable quotes per joined federation, and
/// secret-free Merchant ScruplePay Connector summary.
pub use nostrblue_protocol::scruple_types::{FedMaxQuotes, ScruplePayMerchantSummary};

/// Persisted stranded Nostr Scruple Tip whose P2PK token was minted locally before
/// relay publishing failed (B12 recovery surface).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsentScrupleTip {
    pub id: String,
    pub recipient_pubkey: String,
    pub fed_id: String,
    pub amount_grains: u64,
    pub comment: String,
    pub locktime: u64,
    pub created_at: u64,
    pub last_error: String,
    pub target_event_id: Option<String>,
    pub target_coordinate: Option<String>,
    pub target_kind: Option<u16>,
}

// `ScruplePayMerchantSummary` is imported from `nostrblue_protocol::scruple_types` and re-exported below.

/// Summary of a full 24-word Scruple wallet restore (eCash mints + L1 + Nostr tips).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrupleRestoreReport {
    pub completed_at: u64,
    pub mints_scanned: usize,
    pub mints_failed: Vec<(String, String)>,
    pub ecash_notes_restored: usize,
    pub ecash_grains_restored: u64,
    pub l1_utxos_found: usize,
    pub l1_spendable_grains: u64,
    pub tips_recovered: usize,
    /// Non-fatal post-commit warnings (e.g., relay tip-history or `kind:10022` hiccups).
    #[serde(default)]
    pub warnings: Vec<String>,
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
    pub pending_mint_quotes: Vec<PendingMintQuoteSummary>,
    pub pending_melts: Vec<PendingMeltSummary>,
    pub pending_sends: Vec<PendingSendSummary>,
    pub outgoing_tokens: Vec<OutgoingTokenSummary>,
    pub max_quotes: BTreeMap<String, FedMaxQuotes>,
    pub current_l1_address: Option<String>,
    pub l1_utxos: Vec<SpendableUtxo>,
    pub l1_frozen_outpoints: Vec<String>,
    pub l1_pending_txs: Vec<PendingBroadcastTx>,
    pub l1_dsproofs: Vec<DoubleSpendProofSummary>,
    pub l1_network_dsproof_count: usize,
    pub l1_fee_presets: FeeRatePresets,
    pub l1_utxo_labels: BTreeMap<String, String>,
    pub l1_address_labels: BTreeMap<String, String>,
    pub l1_multisig_vaults: Vec<MultisigVaultSummary>,
    pub my_multisig_pubkey_hex: Option<String>,
    pub electrum_transport_mode: ElectrumTransportMode,
    pub l1_chain_height: u64,
    pub l1_history: Vec<AddressHistoryEntry>,
    pub ecash_history: Vec<EcashTxRecord>,
    pub tip_sqisign_pk: Option<String>,
    /// All SQIsign receiving keys owned by this wallet (active + rotated `pubkey_prev`) (`P1-7`).
    pub all_tip_sqisign_pks: Vec<String>,
    pub my_tip_config: Option<ScrupleTipConfig>,
    pub pending_tips: Vec<PendingScrupleTip>,
    pub unsent_tips: Vec<UnsentScrupleTip>,
    pub scruplepay_connector: Option<ScruplePayMerchantSummary>,
    pub restore_report: Option<ScrupleRestoreReport>,
    pub active_operation: Option<String>,
    pub proving_in_progress: bool,
    pub proving_detail: Option<String>,
    pub cors_warning: Option<String>,
    pub last_error: Option<String>,
    pub last_sync_secs: u64,
    /// Web WASM `navigator.storage.persist()` result (`None` on native or unsupported browsers).
    pub storage_persisted: Option<bool>,
    /// Active SIP-0003 sub-seed slot index (`None` for the primary root compartment).
    pub subseed_index: Option<u32>,
    /// Active compartment storage namespace (`None` = root, `Some("sub{idx}")` or `Some("imp_{cid}")`).
    pub storage_namespace: Option<String>,
    /// Structured identity of the active compartment (`Root`, `Derived`, or `Imported`).
    pub active_compartment: ScrupleCompartmentRef,
    /// `true` when the active compartment was opened from an imported `xslsubA...` envelope.
    pub is_imported_subseed: bool,
    /// Next sequential SIP-0003 child slot tracked on the Root wallet (`>= 1`).
    pub next_subseed_index: u32,
    /// SIP-0003 §3.5 post-restore slot confirmation gate on the Root wallet.
    pub subseed_index_needs_confirmation: bool,
    /// Non-secret metadata for locally imported `xslsubA...` compartments (secrets live in `secure_storage`).
    pub imported_compartments: Vec<ScrupleCompartmentMeta>,
    /// Secret-free summaries of locally created HTLC invoices (preimages remain in encrypted vault).
    pub htlc_invoices: Vec<HtlcInvoiceSummary>,
    pub prefs: ScruplePrefsData,
}

impl ScrupleWalletStore {
    /// Total funded in-flight balance across active deposits and pending eCash sends/melts.
    /// Excludes unfunded `Unpaid` deposit quotes so users never see phantom balance inflation.
    pub fn in_flight_funded_grains(&self) -> u64 {
        let funded_deposits: u64 = self
            .pending_mint_quotes
            .iter()
            .filter(|q| q.is_funded_in_flight())
            .fold(0u64, |acc, q| acc.saturating_add(q.effective_grains()));
        self.ecash_pending_grains.saturating_add(funded_deposits)
    }

    /// Total user funds across Spending (eCash), Saving (L1 spendable + immature + frozen),
    /// and funded in-flight transfers.
    pub fn total_balance_grains(&self) -> u64 {
        self.ecash_balance_grains
            .saturating_add(self.onchain_spendable_grains)
            .saturating_add(self.onchain_immature_grains)
            .saturating_add(self.onchain_frozen_grains)
            .saturating_add(self.in_flight_funded_grains())
    }
}

/// Primary fine-grained global store for the active account's Scruple wallet.
pub static SCRUPLE_WALLET: GlobalStore<ScrupleWalletStore> =
    Global::new(ScrupleWalletStore::default);

/// O(1) per-pubkey LRU cache of users' `kind:10022` Scruple Tip Configurations.
pub static SCRUPLE_TIP_CONFIG_CACHE: GlobalEntityStore<String, ScrupleTipConfig> =
    Global::new(|| EntityMap::new(500));

const MAX_COMMITMENT_RING: usize = 4096;

#[derive(Default)]
struct BoundedCommitmentRing {
    set: std::collections::HashSet<[u8; 32]>,
    order: std::collections::VecDeque<[u8; 32]>,
}

impl BoundedCommitmentRing {
    fn insert(&mut self, cm: [u8; 32]) -> bool {
        if !self.set.insert(cm) {
            return false;
        }
        while self.order.len() >= MAX_COMMITMENT_RING {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
        self.order.push_back(cm);
        true
    }

    fn contains(&self, cm: &[u8; 32]) -> bool {
        self.set.contains(cm)
    }

    fn clear(&mut self) {
        self.set.clear();
        self.order.clear();
    }

    fn recent_hex(&self, cap: usize) -> Vec<String> {
        self.order
            .iter()
            .rev()
            .take(cap)
            .map(hex::encode)
            .collect()
    }
}

/// Federation-verified note commitments (`cm`) from Scruple tips that were either
/// minted locally by this wallet or verified/claimed against the federation.
/// Bounded FIFO ring (4,096 entries, evicting oldest 1-by-1 — no cliff wipe, `P1-7`).
static VERIFIED_TIP_COMMITMENTS: std::sync::LazyLock<std::sync::Mutex<BoundedCommitmentRing>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(BoundedCommitmentRing::default()));

/// Persisted claimed/redeemed note commitments (`cm`) so `ScrupleTokenCard` and
/// `ScrupleTipNotification` immediately show `"✓ Redeemed"` instead of a stale Redeem CTA (`P1-7`).
static CLAIMED_TIP_COMMITMENTS: std::sync::LazyLock<std::sync::Mutex<BoundedCommitmentRing>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(BoundedCommitmentRing::default()));

fn claimed_cms_storage_key(pubkey_hex: &str) -> String {
    format!(
        "nostr_blue_scruple_claimed_cms_{}",
        pubkey_hex.trim().to_ascii_lowercase()
    )
}

/// Record one or more federation-verified Scruple tip note commitments.
pub fn record_verified_tip_commitments(commitments: &[[u8; 32]]) {
    let mut guard = VERIFIED_TIP_COMMITMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for &cm in commitments {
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

/// Record one or more claimed/redeemed Scruple tip note commitments and persist per account.
pub fn record_claimed_tip_commitments(pubkey_hex: Option<&str>, commitments: &[[u8; 32]]) {
    if commitments.is_empty() {
        return;
    }
    let snapshot = {
        let mut guard = CLAIMED_TIP_COMMITMENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut changed = false;
        for &cm in commitments {
            if guard.insert(cm) {
                changed = true;
            }
        }
        changed.then(|| guard.recent_hex(512))
    };
    if let Some(hex_list) = snapshot {
        if let Some(pk) = pubkey_hex
            && !pk.trim().is_empty()
        {
            let _ = crate::platform::storage::set(&claimed_cms_storage_key(pk), &hex_list);
        }
        let next = super::verifier::VERIFIED_TIP_COMMITMENTS_VERSION
            .peek()
            .wrapping_add(1);
        *super::verifier::VERIFIED_TIP_COMMITMENTS_VERSION.write() = next;
    }
}

/// Load persisted claimed tip commitments for `pubkey_hex` on wallet open (`P1-7`).
pub(crate) fn load_persisted_claimed_commitments(pubkey_hex: &str) {
    let saved: Vec<String> =
        crate::platform::storage::get(&claimed_cms_storage_key(pubkey_hex)).unwrap_or_default();
    if saved.is_empty() {
        return;
    }
    let mut guard = CLAIMED_TIP_COMMITMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for h in saved.into_iter().rev() {
        if let Ok(bytes) = hex::decode(h.trim())
            && let Ok(cm) = <[u8; 32]>::try_from(bytes.as_slice())
        {
            guard.insert(cm);
        }
    }
}

/// Whether `cm` has already been redeemed/claimed into this wallet (`P1-7`).
pub fn is_tip_commitment_claimed(cm: &[u8; 32]) -> bool {
    CLAIMED_TIP_COMMITMENTS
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
    CLAIMED_TIP_COMMITMENTS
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scruple_prefs_deserializes_without_new_l1_payto_field() {
        let legacy_json = r#"{
            "auto_load": true,
            "tips_enabled": true,
            "tips_auto_claim": false,
            "display_unit": "grains"
        }"#;
        let parsed: ScruplePrefsData =
            serde_json::from_str(legacy_json).expect("legacy ScruplePrefsData deserializes");
        assert!(parsed.auto_load);
        assert!(parsed.tips_enabled);
        assert!(!parsed.tips_auto_claim);
        assert_eq!(parsed.display_unit, ScrupleDisplayUnit::Grains);
        assert!(parsed.last_published_l1_payto_address.is_none());
    }
}
