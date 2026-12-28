//! Per-pubkey persisted wallet balance snapshot cache for frame-0 `/wallet`
//! Portfolio rendering.
//!
//! Each wallet engine pushes its verified balance here after a successful
//! refresh (`update_*`). Transient fetch failures MUST NOT overwrite a known
//! balance with `0` — only explicit user-triggered disconnects (such as
//! `clear_nwc_sats`) clear an entry.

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
    pub nwc_sats: Option<u64>,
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

pub fn update_cashu_sats(sats: u64) {
    update_field(|s| s.cashu_sats = Some(sats));
}

pub fn update_nwc_sats(sats: u64) {
    update_field(|s| s.nwc_sats = Some(sats));
}

pub fn clear_nwc_sats() {
    update_field(|s| s.nwc_sats = None);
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
