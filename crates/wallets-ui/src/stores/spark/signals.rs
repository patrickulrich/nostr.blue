//! Reactive Dioxus 0.7 global state for the self-custodial Spark Bitcoin
//! Lightning (`/sparkwallet`) wallet and synced non-secret preferences.
//!
//! Strictly follows Dioxus 0.7 performance & borrow contracts:
//! - Field-granular writes via generated `SparkWalletStoreStoreExt` lenses (`!=` guarded)
//! - `Runtime::try_current()` guards so unit tests & non-VDOM tasks never panic
//! - Registered in `src/stores/account_reset.rs` (`CLEARED_AT_LOGOUT`)

use std::collections::{HashMap, HashSet};

use dioxus::prelude::*;
use dioxus_stores::{GlobalStore, Store};
use nostrblue_protocol::CompactSortExt;
use nostrblue_spark::{
    SparkDepositMaxFee, SparkLightningAddress, SparkPaymentRow, SparkTokenHolding,
    SparkUnclaimedDeposit, SparkWalletSnapshot, DEFAULT_AUTO_CLAIM_MAX_SAT_PER_VBYTE,
    DEFAULT_AUTO_CLAIM_PROPORTIONAL_PPM,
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

fn default_auto_claim_max_fee_sat_per_vbyte() -> u64 {
    DEFAULT_AUTO_CLAIM_MAX_SAT_PER_VBYTE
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
    /// Maximum on-chain fee rate (sat/vB) for automatic L1 deposit claims.
    /// Set to `0` to disable automatic claiming and require manual approval for every deposit.
    #[serde(default = "default_auto_claim_max_fee_sat_per_vbyte")]
    pub auto_claim_max_fee_sat_per_vbyte: u64,
    /// Optional flat satoshi ceiling for automatic L1 deposit claims (overrides sat/vB rate when `Some`).
    #[serde(default)]
    pub auto_claim_max_fee_fixed_sats: Option<u64>,
    /// Opt-in Breez cloud real-time sync (disabled by default for privacy).
    #[serde(default)]
    pub real_time_sync_enabled: bool,
}

impl SparkPrefsData {
    /// Resolve the configured automatic on-chain deposit claim ceiling for SDK startup.
    pub fn effective_auto_claim_max_fee(&self) -> SparkDepositMaxFee {
        if let Some(fixed) = self.auto_claim_max_fee_fixed_sats {
            return if fixed == 0 {
                SparkDepositMaxFee::Disabled
            } else {
                SparkDepositMaxFee::FixedSats { amount: fixed }
            };
        }
        if self.auto_claim_max_fee_sat_per_vbyte == 0 {
            SparkDepositMaxFee::Disabled
        } else {
            SparkDepositMaxFee::Rate {
                sat_per_vbyte: self.auto_claim_max_fee_sat_per_vbyte,
                proportional_ppm: Some(DEFAULT_AUTO_CLAIM_PROPORTIONAL_PPM),
                fixed_sats: None,
            }
        }
    }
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
            auto_claim_max_fee_sat_per_vbyte: DEFAULT_AUTO_CLAIM_MAX_SAT_PER_VBYTE,
            auto_claim_max_fee_fixed_sats: None,
            real_time_sync_enabled: false,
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
    /// `true` when more unfiltered payments exist past the currently loaded tail.
    pub payments_has_more: bool,
    /// Sticky flag set once unfiltered pagination hits a page with `has_more == false`.
    /// Prevents a subsequent 50-row `snapshot()` refresh from falsely flipping
    /// `payments_has_more` back to `true` after all rows are already loaded.
    pub payments_exhausted: bool,
    /// Monotonic counter incremented whenever `payments` changes (snapshot merge,
    /// live SDK payment event, or pagination), letting active filtered views in
    /// `SparkActivityTab` reactively refresh without adding new global signals.
    pub payments_revision: u64,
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
            payments_has_more: false,
            payments_exhausted: false,
            payments_revision: 0,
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

/// Merge `incoming` payment rows into `existing`, deduplicating by `row.id`
/// (with `incoming` overwriting `existing` so status/preimage/metadata updates win)
/// and sorting strictly `(timestamp DESC, id DESC)` to match `SparkStoreEngine::list_payments`.
pub(crate) fn merge_payment_rows(
    existing: &[SparkPaymentRow],
    incoming: &[SparkPaymentRow],
) -> Vec<SparkPaymentRow> {
    let mut by_id: HashMap<String, SparkPaymentRow> =
        HashMap::with_capacity(existing.len() + incoming.len());
    for row in existing {
        by_id.insert(row.id.clone(), row.clone());
    }
    for row in incoming {
        by_id.insert(row.id.clone(), row.clone());
    }
    let mut merged: Vec<SparkPaymentRow> = by_id.into_values().collect();
    merged.sort_compact_by(|a, b| b.timestamp.cmp(&a.timestamp).then_with(|| b.id.cmp(&a.id)));
    merged
}

/// Pure reconciliation of a head snapshot page against currently loaded unfiltered
/// payment rows without truncating deeper paginated pages or resurrecting a phantom
/// `payments_has_more` flag once history was already exhausted.
///
/// Returns `(next_payments, payments_changed, next_has_more, next_exhausted)`.
pub(crate) fn reconcile_snapshot_payments(
    same_identity: bool,
    existing: &[SparkPaymentRow],
    was_exhausted: bool,
    incoming_head: &[SparkPaymentRow],
    incoming_has_more: bool,
) -> (Vec<SparkPaymentRow>, bool, bool, bool) {
    if !same_identity {
        let next = incoming_head.to_vec();
        let changed = next != existing;
        return (next, changed, incoming_has_more, !incoming_has_more);
    }

    let merged = merge_payment_rows(existing, incoming_head);
    let changed = merged != existing;

    let (next_has_more, next_exhausted) = if existing.is_empty() {
        (incoming_has_more, !incoming_has_more)
    } else if was_exhausted {
        let existing_ids: HashSet<&str> = existing.iter().map(|p| p.id.as_str()).collect();
        let had_overlap = incoming_head
            .iter()
            .any(|p| existing_ids.contains(p.id.as_str()));
        if !had_overlap && incoming_has_more {
            (true, false)
        } else {
            (false, true)
        }
    } else if !incoming_has_more {
        (false, true)
    } else {
        (true, false)
    };

    (merged, changed, next_has_more, next_exhausted)
}

/// Immediately merge a live SDK payment event row into `SPARK_WALLET.payments`
/// without shifting or truncating loaded tail pages, bumping `payments_revision`
/// so active filtered views in `SparkActivityTab` refresh reactively.
pub(crate) fn upsert_live_payment_row(row: SparkPaymentRow) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = SPARK_WALLET.resolve();
    let next_payments = {
        let payments_lens = store.payments();
        let existing = payments_lens.peek();
        let merged = merge_payment_rows(&existing, std::slice::from_ref(&row));
        if merged == *existing {
            None
        } else {
            Some(merged)
        }
    };
    if let Some(merged) = next_payments {
        store.payments().set(merged);
        let next_rev = store.payments_revision().peek().wrapping_add(1);
        store.payments_revision().set(next_rev);
    }
}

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

    let same_identity = store.identity_pubkey().peek().as_deref()
        == Some(snapshot.identity_pubkey.as_str());
    let (next_payments, payments_changed, next_has_more, next_exhausted) = {
        let payments_lens = store.payments();
        let existing = payments_lens.peek();
        let was_exhausted = *store.payments_exhausted().peek();
        reconcile_snapshot_payments(
            same_identity,
            &existing,
            was_exhausted,
            &snapshot.payments,
            snapshot.payments_has_more,
        )
    };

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
    if payments_changed || !same_identity {
        if payments_changed {
            store.payments().set(next_payments);
        }
        let next_rev = store.payments_revision().peek().wrapping_add(1);
        store.payments_revision().set(next_rev);
    }
    set_if_changed!(payments_has_more, next_has_more);
    set_if_changed!(payments_exhausted, next_exhausted);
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
    store.payments_has_more().set(false);
    store.payments_exhausted().set(false);
    store.payments_revision().set(0);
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

#[cfg(test)]
mod tests {
    use nostrblue_spark::{SparkPaymentDirection, SparkPaymentKind, SparkPaymentStatus};

    use super::*;

    fn row(id: &str, ts: u64, status: SparkPaymentStatus) -> SparkPaymentRow {
        SparkPaymentRow {
            id: id.to_string(),
            direction: SparkPaymentDirection::Receive,
            status,
            kind: SparkPaymentKind::Lightning,
            amount_sats: Some(1_000),
            fees_sats: 0,
            token_display_amount: None,
            token_ticker: None,
            token_name: None,
            timestamp: ts,
            description: None,
            invoice: None,
            payment_hash: None,
            preimage: None,
            txid: None,
            destination_address: None,
            lightning_address: None,
            is_conversion: false,
            conversion_label: None,
        }
    }

    #[test]
    fn merge_payment_rows_deduplicates_updates_and_preserves_descending_order() {
        let existing = vec![
            row("p3", 300, SparkPaymentStatus::Pending),
            row("p2_b", 200, SparkPaymentStatus::Completed),
            row("p1", 100, SparkPaymentStatus::Completed),
        ];
        let mut p3_settled = row("p3", 300, SparkPaymentStatus::Completed);
        p3_settled.preimage = Some("aa".repeat(32));
        let incoming = vec![
            row("p4", 400, SparkPaymentStatus::Completed),
            p3_settled.clone(),
            row("p2_a", 200, SparkPaymentStatus::Completed),
        ];

        let merged = merge_payment_rows(&existing, &incoming);
        let ids: Vec<&str> = merged.iter().map(|r| r.id.as_str()).collect();
        // Strictly (timestamp DESC, id DESC); older tail row `p1` preserved intact.
        assert_eq!(ids, vec!["p4", "p3", "p2_b", "p2_a", "p1"]);
        assert_eq!(merged[1].status, SparkPaymentStatus::Completed);
        assert_eq!(merged[1].preimage, p3_settled.preimage);
    }

    #[test]
    fn reconcile_snapshot_payments_prevents_phantom_has_more_and_handles_disjoint_burst() {
        // 80 loaded rows (exhausted = true); background sync returns head 50 with `has_more = true`.
        let loaded_80: Vec<SparkPaymentRow> = (0..80u64)
            .rev()
            .map(|i| row(&format!("p_{i:03}"), 1_700_000_000 + i, SparkPaymentStatus::Completed))
            .collect();
        let head_50 = loaded_80[..50].to_vec();

        let (merged, changed, has_more, exhausted) =
            reconcile_snapshot_payments(true, &loaded_80, true, &head_50, true);
        assert_eq!(merged.len(), 80, "head snapshot must never truncate loaded pages");
        assert!(!changed);
        assert!(!has_more, "overlapping head refresh must not resurrect phantom Load more");
        assert!(exhausted);

        // Disjoint burst: >50 brand-new payments arrived offline (zero overlap with prior 80).
        let burst_50: Vec<SparkPaymentRow> = (100..150u64)
            .rev()
            .map(|i| row(&format!("p_{i:03}"), 1_700_000_000 + i, SparkPaymentStatus::Completed))
            .collect();
        let (merged_burst, changed_burst, has_more_burst, exhausted_burst) =
            reconcile_snapshot_payments(true, &loaded_80, true, &burst_50, true);
        assert_eq!(merged_burst.len(), 130);
        assert!(changed_burst);
        assert!(
            has_more_burst && !exhausted_burst,
            "disjoint head burst must clear exhausted so user can load the gap"
        );

        // Empty initial cache (was_exhausted = true) hydrated by first real sync with >50 rows.
        let (merged_boot, changed_boot, has_more_boot, exhausted_boot) =
            reconcile_snapshot_payments(true, &[], true, &head_50, true);
        assert_eq!(merged_boot.len(), 50);
        assert!(changed_boot);
        assert!(has_more_boot && !exhausted_boot);

        // Identity switch replaces list outright instead of merging across wallets.
        let other_wallet_rows = vec![row("other_1", 999, SparkPaymentStatus::Completed)];
        let (switched, changed_sw, has_more_sw, exhausted_sw) =
            reconcile_snapshot_payments(false, &loaded_80, false, &other_wallet_rows, false);
        assert_eq!(switched, other_wallet_rows);
        assert!(changed_sw);
        assert!(!has_more_sw && exhausted_sw);
    }
}
