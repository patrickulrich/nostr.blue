//! Per-pubkey persisted wallet balance snapshot cache for frame-0 `/wallet`
//! Portfolio rendering.
//!
//! Each wallet engine pushes its verified balance here after a successful
//! refresh (`update_*`). Transient fetch failures MUST NOT overwrite a known
//! balance with `0` — only explicit user-triggered disconnects (such as
//! `clear_nwc_sats`) clear an entry.

use std::collections::BTreeMap;

use dioxus::prelude::*;
use dioxus_stores::{GlobalStore, Store};
use serde::{Deserialize, Serialize};

const STORAGE_PREFIX: &str = "wallet_balances_v1/";

/// Cached per-rail wallet balances for the active account.
///
/// Every field is strictly `pub` for Dioxus 0.8 `#[derive(Store)]` compliance.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Store)]
pub struct CachedWalletBalances {
    pub spark_sats: Option<u64>,
    pub cashu_sats: Option<u64>,
    /// Non-sat Cashu unit balances (`unit_lowercase -> spendable_minor_units`),
    /// e.g. `"usd" => 1250` ($12.50 USD). Strictly excludes `"sat"` and `"auth"`,
    /// and never inflates `cashu_sats`.
    #[serde(default)]
    pub cashu_other_units: BTreeMap<String, u64>,
    pub nwc_sats: Option<u64>,
    #[serde(default)]
    pub btc_onchain_funding_sats: Option<u64>,
    #[serde(default)]
    pub btc_onchain_nipbc_sats: Option<u64>,
    pub bch_sats: Option<u64>,
    pub scruple_ecash_grains: Option<u64>,
    pub scruple_l1_grains: Option<u64>,
    pub updated_at: u64,
    #[serde(skip)]
    pub loaded_pubkey: Option<String>,
}

/// Global cached balances store hydrated from per-pubkey `platform::storage`.
pub static CACHED_WALLET_BALANCES: GlobalStore<CachedWalletBalances> =
    Global::new(CachedWalletBalances::default);

fn storage_key(pubkey_hex: &str) -> String {
    format!("{STORAGE_PREFIX}{}", pubkey_hex.trim().to_ascii_lowercase())
}

fn current_pubkey_lower() -> Option<String> {
    crate::stores::auth_store::get_pubkey()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

fn persist_snapshot(pk_lower: &str, snap: &CachedWalletBalances) {
    let _ = crate::platform::storage::set(&storage_key(pk_lower), snap);
}

/// Hydrate [`CACHED_WALLET_BALANCES`] from per-pubkey storage if not yet loaded
/// for the current authenticated account.
pub fn load_for_current_account() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let Some(pk_lower) = current_pubkey_lower() else {
        return;
    };
    let mut store = CACHED_WALLET_BALANCES.resolve();
    if store.loaded_pubkey().peek().as_deref() == Some(pk_lower.as_str()) {
        return;
    }
    let mut loaded: CachedWalletBalances = crate::platform::storage::get(&storage_key(&pk_lower))
        .unwrap_or_default();
    loaded.loaded_pubkey = Some(pk_lower);
    store.set(loaded);
}

fn update_field(apply: impl FnOnce(&mut CachedWalletBalances)) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let Some(pk_lower) = current_pubkey_lower() else {
        return;
    };
    load_for_current_account();
    let mut store = CACHED_WALLET_BALANCES.resolve();
    let mut snap = store.peek().clone();
    apply(&mut snap);
    snap.updated_at = crate::platform::timestamp::now_secs();
    snap.loaded_pubkey = Some(pk_lower.clone());
    store.set(snap.clone());
    persist_snapshot(&pk_lower, &snap);
}

pub fn update_spark_sats(sats: u64) {
    update_field(|s| s.spark_sats = Some(sats));
}

pub fn clear_spark_sats() {
    update_field(|s| s.spark_sats = None);
}

fn sanitize_other_cashu_units(raw: BTreeMap<String, u64>) -> BTreeMap<String, u64> {
    let mut clean = BTreeMap::new();
    for (unit, amount) in raw {
        if amount == 0 {
            continue;
        }
        let norm = unit.trim().to_ascii_lowercase();
        if norm.is_empty() || norm == "sat" || norm == "auth" {
            continue;
        }
        let entry = clean.entry(norm).or_insert(0u64);
        *entry = entry.saturating_add(amount);
    }
    clean
}

pub fn update_cashu_sats(sats: u64) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let Some(pk_lower) = current_pubkey_lower() else {
        return;
    };
    load_for_current_account();
    let store = CACHED_WALLET_BALANCES.resolve();
    if *store.cashu_sats().peek() == Some(sats) {
        return;
    }
    store.cashu_sats().set(Some(sats));
    store
        .updated_at()
        .set(crate::platform::timestamp::now_secs());
    if store.loaded_pubkey().peek().as_deref() != Some(pk_lower.as_str()) {
        store.loaded_pubkey().set(Some(pk_lower.clone()));
    }
    let snap = store.peek().clone();
    persist_snapshot(&pk_lower, &snap);
}

/// Update both satoshi (`cashu_sats`) and non-sat (`cashu_other_units`) Cashu
/// balances using field-granular `Store` lenses with `!=` equality guards so
/// unrelated `/wallet` readers (Spark, BCH, Scruple) never re-render.
pub fn update_cashu_balances(sats: u64, other_units: BTreeMap<String, u64>) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let Some(pk_lower) = current_pubkey_lower() else {
        return;
    };
    load_for_current_account();
    let clean_other = sanitize_other_cashu_units(other_units);
    let store = CACHED_WALLET_BALANCES.resolve();
    let sats_changed = *store.cashu_sats().peek() != Some(sats);
    let other_changed = *store.cashu_other_units().peek() != clean_other;
    if !sats_changed && !other_changed {
        return;
    }
    if sats_changed {
        store.cashu_sats().set(Some(sats));
    }
    if other_changed {
        store.cashu_other_units().set(clean_other);
    }
    store
        .updated_at()
        .set(crate::platform::timestamp::now_secs());
    if store.loaded_pubkey().peek().as_deref() != Some(pk_lower.as_str()) {
        store.loaded_pubkey().set(Some(pk_lower.clone()));
    }
    let snap = store.peek().clone();
    persist_snapshot(&pk_lower, &snap);
}

pub fn update_nwc_sats(sats: u64) {
    update_field(|s| s.nwc_sats = Some(sats));
}

pub fn clear_nwc_sats() {
    update_field(|s| s.nwc_sats = None);
}

pub fn update_btc_onchain_funding_sats(sats: u64) {
    update_field(|s| s.btc_onchain_funding_sats = Some(sats));
}

pub fn update_btc_onchain_nipbc_sats(sats: u64) {
    update_field(|s| s.btc_onchain_nipbc_sats = Some(sats));
}

pub fn clear_btc_onchain_sats() {
    update_field(|s| {
        s.btc_onchain_funding_sats = None;
        s.btc_onchain_nipbc_sats = None;
    });
}

pub fn update_bch_sats(sats: u64) {
    update_field(|s| s.bch_sats = Some(sats));
}

pub fn update_scruple_ecash_grains(grains: u64) {
    update_field(|s| s.scruple_ecash_grains = Some(grains));
}

pub fn update_scruple_l1_grains(grains: u64) {
    update_field(|s| s.scruple_l1_grains = Some(grains));
}

/// Pure-memory reset invoked during account logout (`account_reset.rs`).
/// Performs zero storage or network I/O.
pub fn reset_wallet_balance_cache_memory() {
    if dioxus::core::Runtime::try_current().is_some() {
        CACHED_WALLET_BALANCES.resolve().set(CachedWalletBalances::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_wallet_balances_preserves_non_sat_units_separately_from_cashu_sats() {
        let mut other = BTreeMap::new();
        other.insert("USD".to_string(), 1_250);
        other.insert("sat".to_string(), 9_999);
        other.insert("auth".to_string(), 5);
        other.insert("eur".to_string(), 0);
        other.insert("EUR".to_string(), 500);

        let sanitized = sanitize_other_cashu_units(other);
        assert_eq!(sanitized.get("usd"), Some(&1_250));
        assert_eq!(sanitized.get("eur"), Some(&500));
        assert!(!sanitized.contains_key("sat"));
        assert!(!sanitized.contains_key("auth"));

        let snap = CachedWalletBalances {
            cashu_sats: Some(420),
            cashu_other_units: sanitized,
            ..CachedWalletBalances::default()
        };
        let json = serde_json::to_string(&snap).expect("serialize");
        let roundtrip: CachedWalletBalances = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(roundtrip.cashu_sats, Some(420));
        assert_eq!(roundtrip.cashu_other_units.get("usd"), Some(&1_250));
        assert_eq!(roundtrip.cashu_other_units.get("eur"), Some(&500));

        // Legacy persisted JSON without cashu_other_units deserializes cleanly to empty map.
        let legacy: CachedWalletBalances = serde_json::from_str(
            r#"{"spark_sats":100,"cashu_sats":200,"nwc_sats":null,"bch_sats":null,"scruple_ecash_grains":null,"scruple_l1_grains":null,"updated_at":123}"#,
        )
        .expect("legacy json");
        assert_eq!(legacy.cashu_sats, Some(200));
        assert!(legacy.cashu_other_units.is_empty());
    }
}
