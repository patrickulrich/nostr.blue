//! # IndexedDB Wallet Database
//!
//! Browser-native implementation of CDK's `WalletDatabase` trait using IndexedDB.
//! Works identically in Window and Dedicated Web Worker (`WorkerGlobalScope`)
//! contexts via `indexed_db_futures 0.6`.
#![cfg_attr(
    not(all(target_arch = "wasm32", feature = "web", not(feature = "native"))),
    allow(dead_code, unused_imports, unused_variables)
)]
#![cfg_attr(
    all(target_arch = "wasm32", feature = "web", not(feature = "native")),
    allow(dead_code)
)]

#[cfg(not(all(target_arch = "wasm32", feature = "web", not(feature = "native"))))]
mod native_stub;
#[cfg(not(all(target_arch = "wasm32", feature = "web", not(feature = "native"))))]
pub use native_stub::IndexedDbDatabase;

#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
mod migration;
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
pub mod schema;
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
use indexed_db_futures::internals::SystemRepr;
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
use wasm_bindgen::closure::Closure;
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
use wasm_bindgen::{JsCast, JsValue};

/// Keeps the `IDBDatabase.onversionchange` listener alive while the connection
/// is open so a schema upgrade in another tab/worker never deadlocks on a
/// `blocked` event, and detaches it cleanly on drop.
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
struct VersionChangeGuard {
    db: web_sys::IdbDatabase,
    _closure: Closure<dyn FnMut(web_sys::IdbVersionChangeEvent)>,
}

#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
impl std::fmt::Debug for VersionChangeGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VersionChangeGuard").finish_non_exhaustive()
    }
}

#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
impl Drop for VersionChangeGuard {
    fn drop(&mut self) {
        self.db.set_onversionchange(None);
    }
}

/// IndexedDB-backed implementation of `WalletDatabase`.
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
#[derive(Clone, Debug)]
pub struct IndexedDbDatabase {
    db: Rc<Database>,
    _version_change_guard: Rc<VersionChangeGuard>,
}
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
unsafe impl Send for IndexedDbDatabase {}
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
unsafe impl Sync for IndexedDbDatabase {}

#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
impl IndexedDbDatabase {
    pub fn close(&self) {
        let raw_db: &web_sys::IdbDatabase = self.db.as_sys();
        raw_db.set_onversionchange(None);
        (*self.db).clone().close();
    }

    pub(super) fn make_error(msg: String) -> database::Error {
        database::Error::Database(Box::new(std::io::Error::other(msg)))
    }

    /// Open either the legacy per-account database (`seed_tag == None`, importing
    /// any pre-scoping shared DB once) or a fresh seed-scoped v2 database
    /// (`cashu_wallet_db_<pk16>_<seed8>`).
    ///
    /// Returns `(database, legacy_claim_stamp)` where `legacy_claim_stamp` should
    /// be persisted by the main thread to `localStorage` because Dedicated Web
    /// Workers do not have `window.localStorage`.
    pub async fn new_for_account(
        account_pubkey_hex: Option<&str>,
        seed_tag: Option<&str>,
        legacy_claimed_on_host: bool,
        legacy_per_account_claimed_on_host: bool,
    ) -> Result<(Self, Option<String>), database::Error> {
        let account = account_pubkey_hex
            .map(str::trim)
            .filter(|hex| hex.len() >= 16 && hex.chars().all(|c| c.is_ascii_hexdigit()));
        match account {
            Some(hex) => {
                let name = account_seed_db_name(hex, seed_tag);
                let mut claim_stamp = None;
                if seed_tag.is_none() {
                    match import_legacy_database(
                        &name,
                        hex,
                        legacy_claimed_on_host,
                        legacy_per_account_claimed_on_host,
                    )
                    .await
                    {
                        Ok((imported, stamp)) => {
                            if imported {
                                log::info!("Imported the shared wallet database into {name}");
                            }
                            claim_stamp = stamp;
                        }
                        Err(e) => log::warn!(
                            "Could not import the shared wallet database into {name}: {e} \
                             (the wallet re-derives from NIP-60 events and the mints)"
                        ),
                    }
                }
                let db = Self::new_with_name(&name).await?;
                Ok((db, claim_stamp))
            }
            None => Ok((Self::new_with_name(DB_NAME).await?, None)),
        }
    }

    /// Open the wallet database under a specific name.
    pub async fn new_with_name(name: &str) -> Result<Self, database::Error> {
        let open_with_schema = |db_name: &str| {
            let owned = db_name.to_string();
            async move {
                Database::open(&owned)
                    .with_version(DB_VERSION)
                    .with_on_upgrade_needed(|_evt, db| {
                        log::info!("IndexedDB upgrade needed (v{DB_VERSION}), reconciling object stores");
                        for store in ALL_STORES {
                            if !db.object_store_names().any(|name| name == *store) {
                                db.create_object_store(store).build()?;
                            }
                        }
                        for legacy_store in DEPRECATED_STORES {
                            if db.object_store_names().any(|name| name == *legacy_store) {
                                db.delete_object_store(legacy_store)?;
                            }
                        }
                        Ok(())
                    })
                    .await
                    .map_err(|e| Self::make_error(format!("Failed to open database: {:?}", e)))
            }
        };

        let mut db = open_with_schema(name).await?;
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
        let raw_db_ref: &web_sys::IdbDatabase = db.as_sys();
        let raw_db = raw_db_ref.clone();
        let db_for_cb = raw_db.clone();
        let db_name_owned = name.to_string();
        let on_version_change =
            Closure::wrap(Box::new(move |_evt: web_sys::IdbVersionChangeEvent| {
                log::warn!(
                    "IndexedDB '{db_name_owned}' received versionchange from another tab/worker; closing connection"
                );
                db_for_cb.close();
            }) as Box<dyn FnMut(web_sys::IdbVersionChangeEvent)>);
        raw_db.set_onversionchange(Some(on_version_change.as_ref().unchecked_ref()));
        let version_change_guard = Rc::new(VersionChangeGuard {
            db: raw_db,
            _closure: on_version_change,
        });
        log::info!("IndexedDB initialized successfully");
        Ok(Self {
            db: Rc::new(db),
            _version_change_guard: version_change_guard,
        })
    }

    pub(super) async fn get_raw_string(
        &self,
        store_name: &str,
        key: &str,
    ) -> Result<Option<String>, database::Error> {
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
        Ok(Some(json_str))
    }

    pub(super) async fn put_raw_string(
        &self,
        store_name: &str,
        key: &str,
        json_str: &str,
    ) -> Result<(), database::Error> {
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
                .put(json_str)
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

    pub(super) async fn get_value<T>(
        &self,
        store_name: &str,
        key: &str,
    ) -> Result<Option<T>, database::Error>
    where
        T: for<'de> Deserialize<'de>,
    {
        let Some(json_str) = self.get_raw_string(store_name, key).await? else {
            return Ok(None);
        };
        let deserialized: T = serde_json::from_str(&json_str)
            .map_err(|e| Self::make_error(format!("JSON deserialization error: {}", e)))?;
        Ok(Some(deserialized))
    }

    pub(super) async fn put_value<T>(
        &self,
        store_name: &str,
        key: &str,
        value: &T,
    ) -> Result<(), database::Error>
    where
        T: Serialize + ?Sized,
    {
        let json_str = serde_json::to_string(value)
            .map_err(|e| Self::make_error(format!("JSON serialization error: {}", e)))?;
        self.put_raw_string(store_name, key, &json_str).await
    }

    pub(super) async fn delete_value(
        &self,
        store_name: &str,
        key: &str,
    ) -> Result<(), database::Error> {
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

    pub(super) async fn get_all_values<T>(
        &self,
        store_name: &str,
    ) -> Result<Vec<T>, database::Error>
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
            if !js_val.is_undefined()
                && !js_val.is_null()
                && let Some(json_str) = js_val.as_string()
            {
                let deserialized: T = serde_json::from_str(&json_str)
                    .map_err(|e| Self::make_error(format!("JSON deserialization error: {}", e)))?;
                results.push(deserialized);
            }
        }
        Ok(results)
    }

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
        let values: Vec<JsValue> = js_values.collect::<Result<Vec<_>, _>>().map_err(|e| {
            Self::make_error(format!("Value decode error in {}: {:?}", store_name, e))
        })?;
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
            if !val_js.is_undefined()
                && !val_js.is_null()
                && let (Some(key_str), Some(json_str)) = (key_js.as_string(), val_js.as_string())
            {
                let deserialized: T = serde_json::from_str(&json_str)
                    .map_err(|e| Self::make_error(format!("JSON deserialization error: {}", e)))?;
                results.push((key_str, deserialized));
            }
        }
        Ok(results)
    }

    const EXTRAS_PRIMARY_NS: &str = "nostr_blue";
    const EXTRAS_SECONDARY_NS: &str = "wallet_extras";

    fn slot_to_store(slot: &str) -> Result<&'static str, database::Error> {
        match slot {
            "sync_state" => Ok(STORE_SYNC_STATE),
            "pending_mint_secrets" => Ok(STORE_PENDING_SECRETS),
            "in_flight_melt_requests" => Ok(STORE_IN_FLIGHT_MELTS),
            "nutzap_settings" => Ok(STORE_NUTZAP_SETTINGS),
            "pending_nutzaps" => Ok(STORE_PENDING_NUTZAPS),
            "pending_events" => Ok(STORE_PENDING_EVENTS),
            other => Err(Self::make_error(format!(
                "Unknown Cashu localstore extra slot: {other}"
            ))),
        }
    }

    /// Load a nostr.blue-specific JSON persistence slot (`sync_state`,
    /// `pending_mint_secrets`, `in_flight_melt_requests`, `nutzap_settings`,
    /// `pending_nutzaps`, `pending_events`, or `counter_backups`).
    pub async fn load_extra_json(&self, slot: &str) -> Result<Option<String>, database::Error> {
        if slot == "counter_backups" {
            let Some(bytes) = self
                .kv_read(Self::EXTRAS_PRIMARY_NS, Self::EXTRAS_SECONDARY_NS, slot)
                .await?
            else {
                return Ok(None);
            };
            let json = String::from_utf8(bytes)
                .map_err(|e| Self::make_error(format!("Invalid UTF-8 in extra '{slot}': {e}")))?;
            return Ok(Some(json));
        }
        let store_name = Self::slot_to_store(slot)?;
        if store_name == STORE_PENDING_EVENTS {
            let values: Vec<serde_json::Value> = self.get_all_values(STORE_PENDING_EVENTS).await?;
            if values.is_empty() {
                return Ok(None);
            }
            let json = serde_json::to_string(&values)
                .map_err(|e| Self::make_error(format!("Failed serializing pending events: {e}")))?;
            return Ok(Some(json));
        }
        self.get_raw_string(store_name, "current").await
    }

    /// Save a nostr.blue-specific JSON persistence slot.
    pub async fn save_extra_json(&self, slot: &str, json: &str) -> Result<(), database::Error> {
        if slot == "counter_backups" {
            return self
                .kv_write(
                    Self::EXTRAS_PRIMARY_NS,
                    Self::EXTRAS_SECONDARY_NS,
                    slot,
                    json.as_bytes(),
                )
                .await;
        }
        let store_name = Self::slot_to_store(slot)?;
        if store_name == STORE_PENDING_EVENTS {
            return Err(Self::make_error(
                "Writing pending_events via save_extra_json is unsupported".into(),
            ));
        }
        self.put_raw_string(store_name, "current", json).await
    }

    /// Remove a legacy pending event by event_id from `STORE_PENDING_EVENTS`.
    pub async fn remove_pending_event(&self, event_id: &str) -> Result<(), database::Error> {
        self.delete_value(STORE_PENDING_EVENTS, event_id).await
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
