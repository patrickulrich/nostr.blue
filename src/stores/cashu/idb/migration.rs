use super::*;

/// Device-global local-storage sentinel recording which account claimed (or
/// confirmed empty) the pre-scoping shared `cashu_wallet_db` database.
///
/// Mirrors native `wallet_legacy.claimed`: only the FIRST account to claim the
/// shared database imports it, and once reconciled the shared database is
/// cleared and deleted so no subsequent account on the same browser profile can
/// ever inherit another user's proofs or P2PK keys.
const LEGACY_CLAIMED_GLOBAL_MARKER: &str = "nostr.blue/cashu_db_legacy_claimed_v1";

/// Legacy per-account marker kept only for backwards detection of devices that
/// already imported before the global sentinel existed.
const LEGACY_IMPORT_MARKER: &str = "nostr.blue/cashu_db_imported/";

/// Returns `Ok(true)` when an import happened.
pub async fn import_legacy_database(
    account_name: &str,
    pubkey_hex: &str,
) -> Result<bool, database::Error> {
    let Some(prefix) = pubkey_hex.get(..16) else {
        return Ok(false);
    };
    // Device-global sentinel: if ANY account has already claimed (or confirmed
    // empty) the shared legacy DB, later accounts must start fresh.
    if crate::platform::storage::get::<String>(LEGACY_CLAIMED_GLOBAL_MARKER).is_ok() {
        return Ok(false);
    }
    let marker = format!("{LEGACY_IMPORT_MARKER}{prefix}");
    if crate::platform::storage::get::<String>(&marker).is_ok() {
        // Current account already imported under the old per-account marker:
        // promote to the device-global sentinel and scrub the shared legacy DB.
        let _ = crate::platform::storage::set(
            LEGACY_CLAIMED_GLOBAL_MARKER,
            &format!("claimed:{prefix}:{}", crate::platform::timestamp::now_secs()),
        );
        scrub_legacy_database().await;
        return Ok(false);
    }
    let legacy = IndexedDbDatabase::new_with_name(DB_NAME).await?;
    if legacy.all_stores_empty().await? {
        legacy.close();
        // Nothing shared to claim (a fresh device, or an already-scrubbed one).
        let _ = crate::platform::storage::set(LEGACY_CLAIMED_GLOBAL_MARKER, &"empty");
        let _ = crate::platform::storage::set(&marker, &"empty");
        return Ok(false);
    }
    let account = IndexedDbDatabase::new_with_name(account_name).await?;
    let mut snapshot: Vec<(&str, Vec<(JsValue, JsValue)>)> = Vec::with_capacity(ALL_STORES.len());
    for &store in ALL_STORES {
        let pairs = legacy.read_all_raw(store).await?;
        if !pairs.is_empty() {
            snapshot.push((store, pairs));
        }
    }
    if !snapshot.is_empty() {
        account.write_all_stores_atomic(&snapshot).await?;
    }
    // Reconciliation: the import counts only if every store matches.
    let mut mismatches = Vec::new();
    for store in ALL_STORES {
        let (from, to) = (legacy.count_store(store).await?, account.count_store(store).await?);
        if from != to {
            mismatches.push(format!("{store}: {from} vs {to}"));
        }
    }
    if !mismatches.is_empty() {
        legacy.close();
        account.close();
        return Err(IndexedDbDatabase::make_error(format!(
            "record counts differ after import ({})",
            mismatches.join(", ")
        )));
    }
    let stamp = format!("claimed:{prefix}:{}", crate::platform::timestamp::now_secs());
    // Persist the global claim sentinel BEFORE scrubbing so a crash mid-scrub
    // can never let another account re-import the shared database.
    let _ = crate::platform::storage::set(LEGACY_CLAIMED_GLOBAL_MARKER, &stamp);
    let _ = crate::platform::storage::set(&marker, &stamp);

    // Clear and delete the shared legacy DB so Account A's proofs and P2PK keys
    // are completely removed from unscoped storage.
    if let Err(e) = legacy.clear_all_stores_atomic().await {
        log::warn!("Failed to clear legacy shared wallet stores after import: {e}");
    }
    legacy.close();
    account.close();
    delete_legacy_db_handle().await;
    log::info!(
        "Imported the shared wallet database into {account_name} and scrubbed legacy {DB_NAME}"
    );
    Ok(true)
}

async fn scrub_legacy_database() {
    if let Ok(legacy) = IndexedDbDatabase::new_with_name(DB_NAME).await {
        let _ = legacy.clear_all_stores_atomic().await;
        legacy.close();
    }
    delete_legacy_db_handle().await;
}

async fn delete_legacy_db_handle() {
    if let Ok(factory) = indexed_db_futures::factory::DBFactory::new()
        && let Ok(req) = factory.delete_db(DB_NAME)
    {
        let _ = req.await;
    }
}

impl IndexedDbDatabase {
    /// Number of records in `store_name`.
    pub(super) async fn count_store(&self, store_name: &str) -> Result<u32, database::Error> {
        let tx = self
            .db
            .transaction(store_name)
            .with_mode(TransactionMode::Readonly)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(store_name)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let count = store
            .count()
            .await
            .map_err(|e| Self::make_error(format!("Count error: {:?}", e)))?;
        Ok(count)
    }

    /// Every `(key, value)` pair of `store_name`, preserving raw `JsValue`
    /// types (JSON strings as well as `f64` counters in `STORE_KEYSET_COUNTERS`
    /// and `STORE_DERIVATION_COUNTERS`).
    pub(super) async fn read_all_raw(
        &self,
        store_name: &str,
    ) -> Result<Vec<(JsValue, JsValue)>, database::Error> {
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
        let keys = keys_req
            .await
            .map_err(|e| Self::make_error(format!("Get all keys await error: {:?}", e)))?;
        let values = values_req
            .await
            .map_err(|e| Self::make_error(format!("Get all await error: {:?}", e)))?;
        if keys.len() != values.len() {
            return Err(Self::make_error(format!(
                "Key/value count mismatch in {store_name}: {} vs {}",
                keys.len(),
                values.len()
            )));
        }
        let mut pairs = Vec::with_capacity(keys.len());
        for (key, value) in keys.flatten().zip(values.flatten()) {
            if key.is_undefined() || key.is_null() {
                return Err(Self::make_error(format!(
                    "Unexpected null/undefined key in {store_name}"
                )));
            }
            pairs.push((key, value));
        }
        Ok(pairs)
    }

    /// Atomically write raw `(key, value)` pairs across all provided stores in
    /// a single IndexedDB readwrite transaction, aborting on any error and
    /// awaiting the transaction commit result before returning.
    pub(super) async fn write_all_stores_atomic(
        &self,
        snapshot: &[(&str, Vec<(JsValue, JsValue)>)],
    ) -> Result<(), database::Error> {
        let store_names: Vec<&str> = snapshot.iter().map(|(name, _)| *name).collect();
        let tx = self
            .db
            .transaction(store_names.as_slice())
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        for (store_name, pairs) in snapshot {
            let store = match tx.object_store(store_name) {
                Ok(s) => s,
                Err(e) => {
                    let _ = tx.abort().await;
                    return Err(Self::make_error(format!("Store error ({store_name}): {:?}", e)));
                }
            };
            for (key, value) in pairs {
                if let Err(e) = store.put(value).with_key(key).without_key_type().build() {
                    let _ = tx.abort().await;
                    return Err(Self::make_error(format!("Put error ({store_name}): {:?}", e)));
                }
            }
        }
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        Ok(())
    }

    /// Whether every store of this database is empty.
    pub(super) async fn all_stores_empty(&self) -> Result<bool, database::Error> {
        for store in ALL_STORES {
            if self.count_store(store).await? > 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Clear every object store in a single readwrite transaction.
    pub(super) async fn clear_all_stores_atomic(&self) -> Result<(), database::Error> {
        let tx = self
            .db
            .transaction(ALL_STORES)
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        for &store_name in ALL_STORES {
            let store = match tx.object_store(store_name) {
                Ok(s) => s,
                Err(e) => {
                    let _ = tx.abort().await;
                    return Err(Self::make_error(format!("Store error ({store_name}): {:?}", e)));
                }
            };
            if let Err(e) = store.clear() {
                let _ = tx.abort().await;
                return Err(Self::make_error(format!("Clear error ({store_name}): {:?}", e)));
            }
        }
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        Ok(())
    }
}
