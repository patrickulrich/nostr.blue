use super::*;

/// Local-storage marker (one per account) recording that the shared
/// database has been imported into that account's database.
const LEGACY_IMPORT_MARKER: &str = "nostr.blue/cashu_db_imported/";


/// Returns `Ok(true)` when an import happened.
pub async fn import_legacy_database(
    account_name: &str,
    pubkey_hex: &str,
) -> Result<bool, database::Error> {
    let Some(prefix) = pubkey_hex.get(..16) else {
        return Ok(false);
    };
    let marker = format!("{LEGACY_IMPORT_MARKER}{prefix}");
    if crate::platform::storage::get::<String>(&marker).is_ok() {
        return Ok(false);
    }
    let legacy = IndexedDbDatabase::new_with_name(DB_NAME).await?;
    if legacy.all_stores_empty().await? {
        // Nothing shared to claim (a fresh device, or an already-imported one
        // whose shared database a later release removed).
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
        return Err(IndexedDbDatabase::make_error(format!(
            "record counts differ after import ({})",
            mismatches.join(", ")
        )));
    }
    let stamp = format!("imported:{}", crate::platform::timestamp::now_secs());
    let _ = crate::platform::storage::set(&marker, &stamp);
    log::info!(
        "Imported the shared wallet database into {account_name} (the shared database is retained)"
    );
    Ok(true)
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
}
