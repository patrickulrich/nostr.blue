//! # IndexedDB Wallet Database
//!
//! Browser-native implementation of CDK's `WalletDatabase` trait using IndexedDB.
//!
//! ## Overview
//!
//! This module provides persistent storage for Cashu wallet data in web browsers.
//! It implements the `WalletDatabase` trait from CDK, enabling full ecash wallet
//! functionality in WASM environments.
//!
//! ## Storage Model
//!
//! Data is stored as JSON strings in IndexedDB object stores:
//! - `mints` - Mint URLs and their info
//! - `keysets` - Keysets per mint
//! - `keyset_by_id` - Keyset lookup by ID
//! - `keys` - Cryptographic keys
//! - `mint_quotes` - Pending mint (receive) quotes
//! - `melt_quotes` - Pending melt (send) quotes
//! - `proofs` - Ecash proofs (tokens)
//! - `transactions` - Transaction history
//! - `keyset_counters` - Deterministic derivation counters
//!
//! ## Thread Safety
//!
//! In WASM, JavaScript is single-threaded. `Send` and `Sync` are implemented
//! via unsafe impl since there's no actual concurrency. IndexedDB handles
//! transaction serialization internally.
//!
//! ## Storage Limits
//!
//! Subject to browser storage quota (typically ~50MB, varies by browser).
//! Use `navigator.storage.estimate()` to check available space.
//!
//! ## Platform Support
//!
//! This module only compiles on wasm32 targets. A stub type is provided for
//! native targets to allow type checking, but it cannot be instantiated.
#![cfg_attr(
    not(target_arch = "wasm32"),
    allow(dead_code, unused_imports, unused_variables)
)]
#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

#[cfg(not(target_arch = "wasm32"))]
mod native_stub;
#[cfg(not(target_arch = "wasm32"))]
pub use native_stub::IndexedDbDatabase;

#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
mod migration;
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
mod schema;
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
mod wallet_db;

#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
pub use migration::import_legacy_database;
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
pub use schema::account_seed_db_name;

#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
use bitcoin::bip32::DerivationPath;
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
use cdk_common::common::ProofInfo;
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
use cdk_common::database::{self, WalletDatabase};
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
use cdk_common::mint_url::MintUrl;
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
use cdk_common::nuts::{
    CurrencyUnit, Id, KeySet, KeySetInfo, Keys, MintInfo, PublicKey as CashuPublicKey,
    SpendingConditions, State,
};
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
use cdk_common::wallet::{
    MeltQuote, MintQuote, P2PKSigningKey, Transaction, TransactionDirection, TransactionId,
    WalletSaga,
};
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
use indexed_db_futures::database::Database;
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
use indexed_db_futures::prelude::*;
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
use indexed_db_futures::transaction::TransactionMode;
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
use schema::*;
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
use serde::{Deserialize, Serialize};
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
use std::collections::HashMap;
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
use std::rc::Rc;
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
use std::str::FromStr;
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
use wasm_bindgen::JsValue;

/// IndexedDB-backed implementation of WalletDatabase
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
#[derive(Clone, Debug)]
pub struct IndexedDbDatabase {
    db: Rc<Database>,
}
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
unsafe impl Send for IndexedDbDatabase {}
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
unsafe impl Sync for IndexedDbDatabase {}
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
impl IndexedDbDatabase {
    /// Close the underlying database connection.
    ///
    /// Needed by the wasm conformance suite: a `deleteDatabase` request
    /// stalls until every connection is closed, so the handle is closed
    /// explicitly before deleting the per-case database.
    pub fn close(&self) {
        (*self.db).clone().close();
    }
    /// Helper to create a database error from a string
    pub(super) fn make_error(msg: String) -> database::Error {
        database::Error::Database(Box::new(std::io::Error::other(msg)))
    }
    /// Create the wallet database for the signed-in account.
    ///
    /// Each account gets its own database (`cashu_wallet_db_<first 16 hex
    /// chars of the pubkey>`), so a shared device can never open one
    /// account's proofs under another account. The pre-scoping shared
    /// database is imported into the account's database on first use (see
    /// [`import_legacy_database`]). Without a known account the legacy shared
    /// name is kept — the wallet is only opened for a signed-in user.
    pub async fn new() -> Result<Self, database::Error> {
        Self::new_for_seed(None).await
    }

    /// Open either the legacy per-account database (`seed_tag == None`, importing
    /// any pre-scoping shared DB once) or a fresh seed-scoped v2 database
    /// (`cashu_wallet_db_<pk16>_<seed8>`, skipping legacy import so NUT-13
    /// keyset counters always start cleanly at 0).
    pub async fn new_for_seed(seed_tag: Option<&str>) -> Result<Self, database::Error> {
        let account = crate::stores::auth_store::get_pubkey()
            .and_then(|pubkey| crate::utils::nips::nip19::normalize_pubkey(&pubkey).ok())
            .filter(|hex| hex.len() >= 16);
        match account {
            Some(hex) => {
                let name = account_seed_db_name(&hex, seed_tag);
                if seed_tag.is_none() {
                    match import_legacy_database(&name, &hex).await {
                        Ok(true) => log::info!("Imported the shared wallet database into {name}"),
                        Ok(false) => {}
                        Err(e) => log::warn!(
                            "Could not import the shared wallet database into {name}: {e} \
                             (the wallet re-derives from NIP-60 events and the mints)"
                        ),
                    }
                }
                Self::new_with_name(&name).await
            }
            None => Self::new_with_name(DB_NAME).await,
        }
    }

    /// Open the wallet database under a specific name.
    ///
    /// Production always uses [`DB_NAME`]; the wasm conformance suite opens a
    /// uniquely-named database per test case so harness fixtures (which use
    /// fixed IDs) can never leak between cases.
    pub async fn new_with_name(name: &str) -> Result<Self, database::Error> {
        let open_with_schema = |db_name: &str| {
            let owned = db_name.to_string();
            async move {
                Database::open(&owned)
                    .with_version(DB_VERSION)
                    .with_on_upgrade_needed(|_evt, db| {
                        log::info!("IndexedDB upgrade needed, creating object stores");
                        for store in ALL_STORES {
                            if !db.object_store_names().any(|name| name == *store) {
                                db.create_object_store(store).build()?;
                            }
                        }
                        Ok(())
                    })
                    .await
                    .map_err(|e| Self::make_error(format!("Failed to open database: {:?}", e)))
            }
        };

        let mut db = open_with_schema(name).await?;
        // Self-heal an empty shell database left behind if a tab reloaded or
        // closed mid-initial-upgrade before any object stores were committed.
        // Only runs when zero stores exist (provably zero persisted data).
        if db.object_store_names().next().is_none() {
            log::warn!(
                "IndexedDB '{name}' opened with 0 object stores (interrupted initial upgrade); recreating schema"
            );
            db.close();
            if let Ok(factory) = indexed_db_futures::factory::DBFactory::new()
                && let Ok(req) = factory.delete_db(name)
            {
                let _ = req.await;
            }
            db = open_with_schema(name).await?;
        }
        log::info!("IndexedDB initialized successfully");
        Ok(Self { db: Rc::new(db) })
    }
    /// Helper: Get a value from a store with JSON deserialization
    pub(super) async fn get_value<T>(&self, store_name: &str, key: &str) -> Result<Option<T>, database::Error>
    where
        T: for<'de> Deserialize<'de>,
    {
        let tx = self
            .db
            .transaction(store_name)
            .with_mode(TransactionMode::Readonly)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(store_name)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let value_opt = store
            .get::<JsValue, _, _>(key)
            .await
            .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?;
        let Some(value) = value_opt else {
            return Ok(None);
        };
        let json_str = value
            .as_string()
            .ok_or_else(|| Self::make_error("Value is not a string".to_string()))?;
        let deserialized: T = serde_json::from_str(&json_str)
            .map_err(|e| Self::make_error(format!("JSON deserialization error: {}", e)))?;
        Ok(Some(deserialized))
    }
    /// Helper: Put a value into a store with JSON serialization
    pub(super) async fn put_value<T>(
        &self,
        store_name: &str,
        key: &str,
        value: &T,
    ) -> Result<(), database::Error>
    where
        T: Serialize + ?Sized,
    {
        let tx = self
            .db
            .transaction(store_name)
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(store_name)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let json_str = serde_json::to_string(value)
            .map_err(|e| Self::make_error(format!("JSON serialization error: {}", e)))?;
        drop(
            store
                .put(json_str.as_str())
                .with_key(key)
                .without_key_type()
                .build()
                .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?,
        );
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        Ok(())
    }
    /// Helper: Delete a value from a store
    pub(super) async fn delete_value(&self, store_name: &str, key: &str) -> Result<(), database::Error> {
        let tx = self
            .db
            .transaction(store_name)
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(store_name)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        drop(
            store
                .delete(key)
                .build()
                .map_err(|e| Self::make_error(format!("Delete error: {:?}", e)))?,
        );
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        Ok(())
    }
    /// Helper: Get all values from a store
    pub(super) async fn get_all_values<T>(&self, store_name: &str) -> Result<Vec<T>, database::Error>
    where
        T: for<'de> Deserialize<'de>,
    {
        let tx = self
            .db
            .transaction(store_name)
            .with_mode(TransactionMode::Readonly)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(store_name)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let js_values = store
            .get_all::<JsValue>()
            .await
            .map_err(|e| Self::make_error(format!("Get all error: {:?}", e)))?;
        let mut results = Vec::new();
        for js_val_res in js_values {
            let js_val = js_val_res
                .map_err(|e| Self::make_error(format!("Get all item error: {:?}", e)))?;
            if !js_val.is_undefined() && !js_val.is_null()
                && let Some(json_str) = js_val.as_string() {
                    let deserialized: T = serde_json::from_str(&json_str).map_err(|e| {
                        Self::make_error(format!("JSON deserialization error: {}", e))
                    })?;
                    results.push(deserialized);
                }
        }
        Ok(results)
    }
    /// Helper: Get all key-value pairs from a store
    pub(super) async fn get_all_key_values<T>(
        &self,
        store_name: &str,
    ) -> Result<Vec<(String, T)>, database::Error>
    where
        T: for<'de> Deserialize<'de>,
    {
        let tx = self
            .db
            .transaction(store_name)
            .with_mode(TransactionMode::Readonly)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(store_name)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let keys_req = store
            .get_all_keys::<JsValue>()
            .build()
            .map_err(|e| Self::make_error(format!("Get all keys error: {:?}", e)))?;
        let values_req = store
            .get_all::<JsValue>()
            .build()
            .map_err(|e| Self::make_error(format!("Get all error: {:?}", e)))?;
        let js_keys = keys_req
            .await
            .map_err(|e| Self::make_error(format!("Get all keys await error: {:?}", e)))?;
        let js_values = values_req
            .await
            .map_err(|e| Self::make_error(format!("Get all await error: {:?}", e)))?;
        let keys: Vec<JsValue> = js_keys
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| Self::make_error(format!("Key decode error in {}: {:?}", store_name, e)))?;
        let values: Vec<JsValue> = js_values
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| Self::make_error(format!("Value decode error in {}: {:?}", store_name, e)))?;
        if keys.len() != values.len() {
            return Err(Self::make_error(format!(
                "IndexedDB key/value length mismatch in {}: {} keys vs {} values",
                store_name,
                keys.len(),
                values.len()
            )));
        }
        let mut results = Vec::with_capacity(keys.len());
        for (key_js, val_js) in keys.into_iter().zip(values) {
            if !val_js.is_undefined() && !val_js.is_null()
                && let (Some(key_str), Some(json_str)) = (key_js.as_string(), val_js.as_string()) {
                    let deserialized: T = serde_json::from_str(&json_str).map_err(|e| {
                        Self::make_error(format!("JSON deserialization error: {}", e))
                    })?;
                    results.push((key_str, deserialized));
                }
        }
        Ok(results)
    }
    /// Get all pending events
    pub async fn get_all_pending_events(
        &self,
    ) -> Result<Vec<crate::stores::cashu::types::PendingNostrEvent>, database::Error> {
        self.get_all_values(STORE_PENDING_EVENTS).await
    }
    /// Remove a pending event
    pub async fn remove_pending_event(&self, event_id: &str) -> Result<(), database::Error> {
        self.delete_value(STORE_PENDING_EVENTS, event_id).await
    }
    /// Save sync state for incremental Nostr event fetching
    pub async fn save_sync_state(
        &self,
        state: &crate::stores::cashu::types::SyncState,
    ) -> Result<(), database::Error> {
        self.put_value(STORE_SYNC_STATE, "current", state).await
    }
    /// Load sync state for incremental Nostr event fetching
    pub async fn load_sync_state(
        &self,
    ) -> Result<Option<crate::stores::cashu::types::SyncState>, database::Error> {
        self.get_value(STORE_SYNC_STATE, "current").await
    }
    /// Clear sync state (forces full resync on next fetch)
    pub async fn clear_sync_state(&self) -> Result<(), database::Error> {
        self.delete_value(STORE_SYNC_STATE, "current").await
    }
    /// Save pending mint secrets with timestamps
    ///
    /// These track proofs that are currently pending at the mint level
    /// (e.g., during lightning payments). Persisting ensures we don't lose
    /// this state on app restart.
    pub async fn save_pending_mint_secrets(
        &self,
        secrets: &std::collections::HashMap<String, u64>,
    ) -> Result<(), database::Error> {
        self.put_value(STORE_PENDING_SECRETS, "current", secrets)
            .await
    }
    /// Load pending mint secrets
    ///
    /// Returns the map of proof secrets to timestamps, or None if no data exists.
    pub async fn load_pending_mint_secrets(
        &self,
    ) -> Result<Option<std::collections::HashMap<String, u64>>, database::Error> {
        self.get_value(STORE_PENDING_SECRETS, "current").await
    }
    /// Clear pending mint secrets
    pub async fn clear_pending_mint_secrets(&self) -> Result<(), database::Error> {
        self.delete_value(STORE_PENDING_SECRETS, "current").await
    }
    /// Save in-flight melt requests for crash recovery
    ///
    /// CRITICAL: This must be called BEFORE the melt network call to ensure
    /// we can recover change proofs if the app crashes during the operation.
    /// The melt operation should be aborted if this fails.
    pub async fn save_in_flight_melt_requests(
        &self,
        requests: &[crate::stores::cashu::types::InFlightMeltRequest],
    ) -> Result<(), database::Error> {
        self.put_value(STORE_IN_FLIGHT_MELTS, "current", requests)
            .await
    }
    /// Load in-flight melt requests for crash recovery
    ///
    /// Returns the list of in-flight melt requests from the previous session,
    /// or None if no data exists.
    pub async fn load_in_flight_melt_requests(
        &self,
    ) -> Result<Option<Vec<crate::stores::cashu::types::InFlightMeltRequest>>, database::Error>
    {
        self.get_value(STORE_IN_FLIGHT_MELTS, "current").await
    }
    /// Clear in-flight melt requests after recovery is complete
    pub async fn clear_in_flight_melt_requests(&self) -> Result<(), database::Error> {
        self.delete_value(STORE_IN_FLIGHT_MELTS, "current").await
    }
    /// Save nutzap settings (NutzapInfo)
    ///
    /// Persists the user's nutzap configuration including P2PK pubkey,
    /// accepted mints, and delivery relays.
    pub async fn save_nutzap_settings(
        &self,
        settings: &crate::stores::cashu::nutzap::NutzapInfo,
    ) -> Result<(), database::Error> {
        self.put_value(STORE_NUTZAP_SETTINGS, "current", settings)
            .await
    }
    /// Load nutzap settings
    ///
    /// Returns the saved nutzap configuration, or None if not configured.
    pub async fn load_nutzap_settings(
        &self,
    ) -> Result<Option<crate::stores::cashu::nutzap::NutzapInfo>, database::Error> {
        self.get_value(STORE_NUTZAP_SETTINGS, "current").await
    }
    /// Save pending nutzaps awaiting redemption
    ///
    /// Persists nutzaps that have been received but not yet redeemed.
    pub async fn save_pending_nutzaps(
        &self,
        nutzaps: &[crate::stores::cashu::nutzap::PendingNutzap],
    ) -> Result<(), database::Error> {
        self.put_value(STORE_PENDING_NUTZAPS, "current", nutzaps)
            .await
    }
    /// Load pending nutzaps
    ///
    /// Returns the list of pending nutzaps, or None if none exist.
    pub async fn load_pending_nutzaps(
        &self,
    ) -> Result<Option<Vec<crate::stores::cashu::nutzap::PendingNutzap>>, database::Error> {
        self.get_value(STORE_PENDING_NUTZAPS, "current").await
    }

    #[cfg(test)]
    pub(crate) async fn put_corrupt_counter_for_test(
        &self,
        is_derivation: bool,
        key: &str,
    ) -> Result<(), database::Error> {
        let store_name = if is_derivation {
            STORE_DERIVATION_COUNTERS
        } else {
            STORE_KEYSET_COUNTERS
        };
        self.put_value(store_name, key, &"corrupt-not-a-number")
            .await
    }
}
