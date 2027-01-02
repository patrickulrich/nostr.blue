use super::*;

/// Import the pre-scoping shared `cashu_wallet_db` database into `account_name`
/// on first use, returning `(imported, legacy_claim_stamp)`.
///
/// Because Dedicated Web Workers do not have access to `window.localStorage`,
/// the host checks `LEGACY_CLAIMED_GLOBAL_MARKER` and `LEGACY_IMPORT_MARKER`
/// before sending `Init` and persists the returned `legacy_claim_stamp` back to
/// `localStorage` once `Init` resolves.
pub async fn import_legacy_database(
    account_name: &str,
    pubkey_hex: &str,
    legacy_claimed_on_host: bool,
    legacy_per_account_claimed_on_host: bool,
) -> Result<(bool, Option<String>), database::Error> {
    let Some(prefix) = pubkey_hex.get(..16) else {
        return Ok((false, None));
    };
    if legacy_claimed_on_host {
        return Ok((false, None));
    }
    if legacy_per_account_claimed_on_host {
        let stamp = format!("claimed:{prefix}:{}", crate::now_secs());
        scrub_legacy_database().await;
        return Ok((false, Some(stamp)));
    }
    let legacy = IndexedDbDatabase::new_with_name(DB_NAME).await?;
    if legacy.all_stores_empty().await? {
        legacy.close();
        return Ok((false, Some("empty".to_string())));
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
    let mut mismatches = Vec::new();
    for store in ALL_STORES {
        let (from, to) = (
            legacy.count_store(store).await?,
            account.count_store(store).await?,
        );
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
    let stamp = format!("claimed:{prefix}:{}", crate::now_secs());
    if let Err(e) = legacy.clear_all_stores_atomic().await {
        log::warn!("Failed to clear legacy shared wallet stores after import: {e}");
    }
    legacy.close();
    account.close();
    delete_legacy_db_handle().await;
    log::info!(
        "Imported the shared wallet database into {account_name} and scrubbed legacy {DB_NAME}"
    );
    Ok((true, Some(stamp)))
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
                    return Err(Self::make_error(format!(
                        "Store error ({store_name}): {:?}",
                        e
                    )));
                }
            };
            for (key, value) in pairs {
                if let Err(e) = store.put(value).with_key(key).without_key_type().build() {
                    let _ = tx.abort().await;
                    return Err(Self::make_error(format!(
                        "Put error ({store_name}): {:?}",
                        e
                    )));
                }
            }
        }
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        Ok(())
    }

    pub(super) async fn all_stores_empty(&self) -> Result<bool, database::Error> {
        for store in ALL_STORES {
            if self.count_store(store).await? > 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }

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
                    return Err(Self::make_error(format!(
                        "Store error ({store_name}): {:?}",
                        e
                    )));
                }
            };
            if let Err(e) = store.clear() {
                let _ = tx.abort().await;
                return Err(Self::make_error(format!(
                    "Clear error ({store_name}): {:?}",
                    e
                )));
            }
        }
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        Ok(())
    }
}
