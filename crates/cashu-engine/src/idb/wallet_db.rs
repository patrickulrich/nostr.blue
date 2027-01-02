use nostrblue_protocol::CompactSortExt;
use super::*;

#[async_trait::async_trait(?Send)]
impl WalletDatabase<database::Error> for IndexedDbDatabase {
    async fn add_mint(
        &self,
        mint_url: MintUrl,
        mint_info: Option<MintInfo>,
    ) -> Result<(), database::Error> {
        let key = mint_url.to_string();
        self.put_value(STORE_MINTS, &key, &mint_info).await
    }
    async fn remove_mint(&self, mint_url: MintUrl) -> Result<(), database::Error> {
        let key = mint_url.to_string();
        self.delete_value(STORE_MINTS, &key).await
    }
    async fn get_mint(&self, mint_url: MintUrl) -> Result<Option<MintInfo>, database::Error> {
        let key = mint_url.to_string();
        self.get_value::<Option<MintInfo>>(STORE_MINTS, &key)
            .await
            .map(|opt| opt.flatten())
    }
    async fn get_mints(&self) -> Result<HashMap<MintUrl, Option<MintInfo>>, database::Error> {
        let key_values = self
            .get_all_key_values::<Option<MintInfo>>(STORE_MINTS)
            .await?;
        let mut result = HashMap::new();
        for (key_str, mint_info) in key_values {
            match MintUrl::from_str(&key_str) {
                Ok(mint_url) => {
                    result.insert(mint_url, mint_info);
                }
                Err(e) => {
                    log::warn!("Failed to parse stored mint URL '{}': {:?}", key_str, e);
                }
            }
        }
        log::debug!("Loaded {} mints from IndexedDB", result.len());
        Ok(result)
    }
    async fn update_mint_url(
        &self,
        old_mint_url: MintUrl,
        new_mint_url: MintUrl,
    ) -> Result<(), database::Error> {
        if old_mint_url == new_mint_url {
            return Ok(());
        }
        log::info!(
            "Migrating mint URL from {} to {}",
            old_mint_url,
            new_mint_url
        );
        let tx = self
            .db
            .transaction([
                STORE_MINTS,
                STORE_KEYSETS,
                STORE_PROOFS,
                STORE_MINT_QUOTES,
                // Melt quotes are keyed by mint URL too; leaving them out
                // kept them under the old URL after a rename.
                STORE_MELT_QUOTES,
                STORE_TRANSACTIONS,
                // Incomplete sagas carry `mint_url` too; migrate them so crash
                // recovery still matches the renamed mint.
                STORE_SAGAS,
            ])
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let old_url_str = old_mint_url.to_string();
        let new_url_str = new_mint_url.to_string();
        let migrate_result: Result<(), database::Error> = async {
            {
                let mints_store = tx
                    .object_store(STORE_MINTS)
                    .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
                if mints_store
                    .get::<JsValue, _, _>(new_url_str.as_str())
                    .await
                    .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
                    .is_some()
                {
                    return Err(Self::make_error(format!(
                        "Cannot migrate: destination mint URL {} already exists in STORE_MINTS. \
                        This would overwrite existing mint data.",
                        new_url_str,
                    )));
                }
                let keysets_store = tx
                    .object_store(STORE_KEYSETS)
                    .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
                if keysets_store
                    .get::<JsValue, _, _>(new_url_str.as_str())
                    .await
                    .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
                    .is_some()
                {
                    return Err(Self::make_error(format!(
                        "Cannot migrate: destination mint URL {} already exists in STORE_KEYSETS. \
                        This would overwrite existing keyset data.",
                        new_url_str,
                    )));
                }
                log::debug!(
                    "Destination mint URL validation passed - no existing data will be overwritten"
                );
            }
            {
                let store = tx
                    .object_store(STORE_MINTS)
                    .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
                if let Some(value) = store
                    .get::<JsValue, _, _>(old_url_str.as_str())
                    .await
                    .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
                {
                    drop(store
                        .put(&value)
                        .with_key(new_url_str.as_str())
                        .without_key_type()
                        .build()
                        .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
                    drop(store
                        .delete(old_url_str.as_str())
                        .build()
                        .map_err(|e| Self::make_error(format!("Delete error: {:?}", e)))?);
                    log::debug!("Migrated mint info");
                }
            }
            {
                let store = tx
                    .object_store(STORE_KEYSETS)
                    .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
                if let Some(value) = store
                    .get::<JsValue, _, _>(old_url_str.as_str())
                    .await
                    .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
                {
                    drop(store
                        .put(&value)
                        .with_key(new_url_str.as_str())
                        .without_key_type()
                        .build()
                        .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
                    drop(store
                        .delete(old_url_str.as_str())
                        .build()
                        .map_err(|e| Self::make_error(format!("Delete error: {:?}", e)))?);
                    log::debug!("Migrated keysets");
                }
            }
            {
                let store = tx
                    .object_store(STORE_PROOFS)
                    .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
                let get_all_request = store
                    .get_all::<JsValue>()
                    .build()
                    .map_err(|e| Self::make_error(format!("Get all error: {:?}", e)))?;
                let get_all_keys_request = store
                    .get_all_keys::<JsValue>()
                    .build()
                    .map_err(|e| Self::make_error(format!("Get all keys error: {:?}", e)))?;
                let all_values: Vec<JsValue> = get_all_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all await error: {:?}", e)))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| Self::make_error(format!("Value decode error: {:?}", e)))?;
                let all_keys: Vec<JsValue> = get_all_keys_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all keys await error: {:?}", e)))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| Self::make_error(format!("Key decode error: {:?}", e)))?;
                if all_keys.len() != all_values.len() {
                    return Err(Self::make_error(format!(
                        "STORE_PROOFS key/value length mismatch: {} vs {}",
                        all_keys.len(),
                        all_values.len()
                    )));
                }
                let mut migrated_count = 0;
                for (key, value) in all_keys.into_iter().zip(all_values) {
                    if !key.is_undefined() && !key.is_null() {
                        let json_str = value
                            .as_string()
                            .ok_or_else(|| Self::make_error("Value is not a string".to_string()))?;
                        let proof_info: ProofInfo = serde_json::from_str(&json_str).map_err(|e| {
                            Self::make_error(format!("JSON deserialization error: {}", e))
                        })?;
                        if proof_info.mint_url == old_mint_url {
                            let mut updated_proof = proof_info;
                            updated_proof.mint_url = new_mint_url.clone();
                            let json = serde_json::to_string(&updated_proof).map_err(|e| {
                                Self::make_error(format!("JSON serialization error: {}", e))
                            })?;
                            drop(store
                                .put(json.as_str())
                                .with_key(&key)
                                .without_key_type()
                                .build()
                                .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
                            migrated_count += 1;
                        }
                    }
                }
                log::debug!("Migrated {} proofs", migrated_count);
            }
            {
                let store = tx
                    .object_store(STORE_MINT_QUOTES)
                    .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
                let get_all_request = store
                    .get_all::<JsValue>()
                    .build()
                    .map_err(|e| Self::make_error(format!("Get all error: {:?}", e)))?;
                let get_all_keys_request = store
                    .get_all_keys::<JsValue>()
                    .build()
                    .map_err(|e| Self::make_error(format!("Get all keys error: {:?}", e)))?;
                let all_values: Vec<JsValue> = get_all_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all await error: {:?}", e)))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| Self::make_error(format!("Value decode error: {:?}", e)))?;
                let all_keys: Vec<JsValue> = get_all_keys_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all keys await error: {:?}", e)))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| Self::make_error(format!("Key decode error: {:?}", e)))?;
                if all_keys.len() != all_values.len() {
                    return Err(Self::make_error(format!(
                        "STORE_MINT_QUOTES key/value length mismatch: {} vs {}",
                        all_keys.len(),
                        all_values.len()
                    )));
                }
                let mut migrated_count = 0;
                for (key, value) in all_keys.into_iter().zip(all_values) {
                    if !key.is_undefined() && !key.is_null() {
                        let json_str = value
                            .as_string()
                            .ok_or_else(|| Self::make_error("Value is not a string".to_string()))?;
                        let mint_quote: MintQuote = serde_json::from_str(&json_str).map_err(|e| {
                            Self::make_error(format!("JSON deserialization error: {}", e))
                        })?;
                        if mint_quote.mint_url == old_mint_url {
                            let mut updated_quote = mint_quote;
                            updated_quote.mint_url = new_mint_url.clone();
                            let json = serde_json::to_string(&updated_quote).map_err(|e| {
                                Self::make_error(format!("JSON serialization error: {}", e))
                            })?;
                            drop(store
                                .put(json.as_str())
                                .with_key(&key)
                                .without_key_type()
                                .build()
                                .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
                            migrated_count += 1;
                        }
                    }
                }
                log::debug!("Migrated {} mint quotes", migrated_count);
            }
            {
                // Melt quotes carry the mint URL too; without this pass they
                // stayed under the old URL and in-flight melts became invisible.
                let store = tx
                    .object_store(STORE_MELT_QUOTES)
                    .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
                let get_all_request = store
                    .get_all::<JsValue>()
                    .build()
                    .map_err(|e| Self::make_error(format!("Get all error: {:?}", e)))?;
                let get_all_keys_request = store
                    .get_all_keys::<JsValue>()
                    .build()
                    .map_err(|e| Self::make_error(format!("Get all keys error: {:?}", e)))?;
                let all_values: Vec<JsValue> = get_all_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all await error: {:?}", e)))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| Self::make_error(format!("Value decode error: {:?}", e)))?;
                let all_keys: Vec<JsValue> = get_all_keys_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all keys await error: {:?}", e)))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| Self::make_error(format!("Key decode error: {:?}", e)))?;
                if all_keys.len() != all_values.len() {
                    return Err(Self::make_error(format!(
                        "STORE_MELT_QUOTES key/value length mismatch: {} vs {}",
                        all_keys.len(),
                        all_values.len()
                    )));
                }
                let mut migrated_count = 0;
                for (key, value) in all_keys.into_iter().zip(all_values) {
                    if !key.is_undefined() && !key.is_null() {
                        let json_str = value
                            .as_string()
                            .ok_or_else(|| Self::make_error("Value is not a string".to_string()))?;
                        let mut melt_quote: MeltQuote = serde_json::from_str(&json_str).map_err(|e| {
                            Self::make_error(format!("JSON deserialization error: {}", e))
                        })?;
                        if melt_quote.mint_url.as_ref() == Some(&old_mint_url) {
                            melt_quote.mint_url = Some(new_mint_url.clone());
                            let json = serde_json::to_string(&melt_quote).map_err(|e| {
                                Self::make_error(format!("JSON serialization error: {}", e))
                            })?;
                            drop(store
                                .put(json.as_str())
                                .with_key(&key)
                                .without_key_type()
                                .build()
                                .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
                            migrated_count += 1;
                        }
                    }
                }
                log::debug!("Migrated {} melt quotes", migrated_count);
            }
            {
                let store = tx
                    .object_store(STORE_TRANSACTIONS)
                    .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
                let get_all_request = store
                    .get_all::<JsValue>()
                    .build()
                    .map_err(|e| Self::make_error(format!("Get all error: {:?}", e)))?;
                let get_all_keys_request = store
                    .get_all_keys::<JsValue>()
                    .build()
                    .map_err(|e| Self::make_error(format!("Get all keys error: {:?}", e)))?;
                let all_values: Vec<JsValue> = get_all_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all await error: {:?}", e)))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| Self::make_error(format!("Value decode error: {:?}", e)))?;
                let all_keys: Vec<JsValue> = get_all_keys_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all keys await error: {:?}", e)))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| Self::make_error(format!("Key decode error: {:?}", e)))?;
                if all_keys.len() != all_values.len() {
                    return Err(Self::make_error(format!(
                        "STORE_TRANSACTIONS key/value length mismatch: {} vs {}",
                        all_keys.len(),
                        all_values.len()
                    )));
                }
                let mut migrated_count = 0;
                for (key, value) in all_keys.into_iter().zip(all_values) {
                    if !key.is_undefined() && !key.is_null() {
                        let json_str = value
                            .as_string()
                            .ok_or_else(|| Self::make_error("Value is not a string".to_string()))?;
                        let transaction: Transaction =
                            serde_json::from_str(&json_str).map_err(|e| {
                                Self::make_error(format!("JSON deserialization error: {}", e))
                            })?;
                        if transaction.mint_url == old_mint_url {
                            let mut updated_tx = transaction;
                            updated_tx.mint_url = new_mint_url.clone();
                            let json = serde_json::to_string(&updated_tx).map_err(|e| {
                                Self::make_error(format!("JSON serialization error: {}", e))
                            })?;
                            drop(store
                                .put(json.as_str())
                                .with_key(&key)
                                .without_key_type()
                                .build()
                                .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
                            migrated_count += 1;
                        }
                    }
                }
                log::debug!("Migrated {} transactions", migrated_count);
            }
            {
                let store = tx
                    .object_store(STORE_SAGAS)
                    .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
                let get_all_request = store
                    .get_all::<JsValue>()
                    .build()
                    .map_err(|e| Self::make_error(format!("Get all error: {:?}", e)))?;
                let get_all_keys_request = store
                    .get_all_keys::<JsValue>()
                    .build()
                    .map_err(|e| Self::make_error(format!("Get all keys error: {:?}", e)))?;
                let all_values: Vec<JsValue> = get_all_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all await error: {:?}", e)))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| Self::make_error(format!("Value decode error: {:?}", e)))?;
                let all_keys: Vec<JsValue> = get_all_keys_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all keys await error: {:?}", e)))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| Self::make_error(format!("Key decode error: {:?}", e)))?;
                if all_keys.len() != all_values.len() {
                    return Err(Self::make_error(format!(
                        "STORE_SAGAS key/value length mismatch: {} vs {}",
                        all_keys.len(),
                        all_values.len()
                    )));
                }
                let mut migrated_count = 0;
                for (key, value) in all_keys.into_iter().zip(all_values) {
                    if !key.is_undefined() && !key.is_null() {
                        let json_str = value
                            .as_string()
                            .ok_or_else(|| Self::make_error("Value is not a string".to_string()))?;
                        let mut saga: WalletSaga = serde_json::from_str(&json_str).map_err(|e| {
                            Self::make_error(format!("JSON deserialization error: {}", e))
                        })?;
                        if saga.mint_url == old_mint_url {
                            saga.mint_url = new_mint_url.clone();
                            let json = serde_json::to_string(&saga).map_err(|e| {
                                Self::make_error(format!("JSON serialization error: {}", e))
                            })?;
                            drop(store
                                .put(json.as_str())
                                .with_key(&key)
                                .without_key_type()
                                .build()
                                .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
                            migrated_count += 1;
                        }
                    }
                }
                log::debug!("Migrated {} sagas", migrated_count);
            }
            Ok(())
        }
        .await;
        if let Err(err) = migrate_result {
            let _ = tx.abort().await;
            return Err(err);
        }
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        log::info!(
            "Successfully migrated all data from {} to {}",
            old_mint_url,
            new_mint_url
        );
        Ok(())
    }
    async fn add_mint_keysets(
        &self,
        mint_url: MintUrl,
        keysets: Vec<KeySetInfo>,
    ) -> Result<(), database::Error> {
        if keysets.is_empty() {
            return Ok(());
        }
        let tx = self
            .db
            .transaction([STORE_KEYSETS, STORE_KEYSET_BY_ID, STORE_KEYS])
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let keysets_store = tx
            .object_store(STORE_KEYSETS)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let keyset_by_id_store = tx
            .object_store(STORE_KEYSET_BY_ID)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let keys_store = tx
            .object_store(STORE_KEYS)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;

        // NUT-13 u32 keyset-ID collision guard (matches CDK's reference WalletDatabase):
        // reject any distinct keyset ID whose truncated 32-bit NUT-13 derivation index
        // collides with an already-stored (in STORE_KEYSET_BY_ID or STORE_KEYS) or sibling keyset ID.
        let mut u32_to_ids: std::collections::HashMap<u32, Vec<Id>> =
            std::collections::HashMap::new();
        let all_stored_keysets = keyset_by_id_store
            .get_all::<JsValue>()
            .await
            .map_err(|e| Self::make_error(format!("GetAll error: {:?}", e)))?;
        for val_res in all_stored_keysets {
            if let Ok(val) = val_res
                && let Some(s) = val.as_string()
                && let Ok(ks) = serde_json::from_str::<KeySetInfo>(&s)
            {
                u32_to_ids.entry(u32::from(ks.id)).or_default().push(ks.id);
            }
        }
        let all_stored_key_ids: Vec<JsValue> = keys_store
            .get_all_keys::<JsValue>()
            .build()
            .map_err(|e| Self::make_error(format!("Get all keys error: {:?}", e)))?
            .await
            .map_err(|e| Self::make_error(format!("Get all keys await error: {:?}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| Self::make_error(format!("Key decode error: {:?}", e)))?;
        for key_val in all_stored_key_ids {
            if let Some(s) = key_val.as_string()
                && let Ok(existing_id) = Id::from_str(&s)
            {
                u32_to_ids
                    .entry(u32::from(existing_id))
                    .or_default()
                    .push(existing_id);
            }
        }
        for keyset in &keysets {
            let short_id = u32::from(keyset.id);
            if let Some(existing_ids) = u32_to_ids.get(&short_id)
                && let Some(&existing_id) = existing_ids.iter().find(|&&id| id != keyset.id)
            {
                log::warn!(
                    "NUT-13 u32 keyset ID collision: incoming {} collides with existing {} (u32={})",
                    keyset.id,
                    existing_id,
                    short_id
                );
                drop(keys_store);
                drop(keyset_by_id_store);
                drop(keysets_store);
                let _ = tx.abort().await;
                return Err(database::Error::Duplicate);
            }
            u32_to_ids.entry(short_id).or_default().push(keyset.id);
        }
        drop(keys_store);

        let key = mint_url.to_string();
        let existing_keysets: Vec<KeySetInfo> = match keysets_store
            .get::<JsValue, _, _>(key.as_str())
            .await
            .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
        {
            Some(v) => {
                let s = v.as_string().ok_or_else(|| {
                    Self::make_error("Corrupt keysets entry: value is not a string".to_string())
                })?;
                serde_json::from_str(&s).map_err(|e| {
                    Self::make_error(format!("Corrupt keysets JSON for {key}: {e}"))
                })?
            }
            None => Vec::new(),
        };
        let mut merged_by_id: std::collections::HashMap<Id, KeySetInfo> = existing_keysets
            .into_iter()
            .map(|ks| (ks.id, ks))
            .collect();
        for keyset in keysets {
            let entry = merged_by_id
                .entry(keyset.id)
                .and_modify(|existing| {
                    existing.unit = keyset.unit.clone();
                    existing.active = keyset.active;
                    existing.input_fee_ppk = keyset.input_fee_ppk;
                    existing.final_expiry = keyset.final_expiry;
                })
                .or_insert(keyset);
            let keyset_key = entry.id.to_string();
            let keyset_json = serde_json::to_string(entry)
                .map_err(|e| Self::make_error(format!("JSON serialization error: {}", e)))?;
            drop(keyset_by_id_store
                .put(keyset_json.as_str())
                .with_key(keyset_key.as_str())
                .without_key_type()
                .build()
                .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
        }
        let merged_vec: Vec<KeySetInfo> = merged_by_id.into_values().collect();
        let json_str = serde_json::to_string(&merged_vec)
            .map_err(|e| Self::make_error(format!("JSON serialization error: {}", e)))?;
        drop(keysets_store
            .put(json_str.as_str())
            .with_key(key.as_str())
            .without_key_type()
            .build()
            .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        Ok(())
    }
    async fn get_mint_keysets(
        &self,
        mint_url: MintUrl,
    ) -> Result<Option<Vec<KeySetInfo>>, database::Error> {
        let key = mint_url.to_string();
        let stored: Option<Vec<KeySetInfo>> = self.get_value(STORE_KEYSETS, &key).await?;
        Ok(stored.filter(|v| !v.is_empty()))
    }
    async fn get_keyset_by_id(
        &self,
        keyset_id: &Id,
    ) -> Result<Option<KeySetInfo>, database::Error> {
        let key = keyset_id.to_string();
        self.get_value(STORE_KEYSET_BY_ID, &key).await
    }
    async fn add_mint_quote(&self, quote: MintQuote) -> Result<(), database::Error> {
        let tx = self
            .db
            .transaction(STORE_MINT_QUOTES)
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(STORE_MINT_QUOTES)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let existing: Option<MintQuote> = match store
            .get::<JsValue, _, _>(quote.id.as_str())
            .await
            .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
        {
            Some(v) => {
                let s = v.as_string().ok_or_else(|| {
                    Self::make_error("Corrupt mint quote: value is not a string".to_string())
                })?;
                Some(serde_json::from_str(&s).map_err(|e| {
                    Self::make_error(format!("Corrupt mint quote JSON for {}: {e}", quote.id))
                })?)
            }
            None => None,
        };
        let mut quote_to_save = quote;
        if let Some(existing) = existing {
            if existing.version != quote_to_save.version {
                return Err(database::Error::ConcurrentUpdate);
            }
            quote_to_save.version = quote_to_save.version.wrapping_add(1);
        }
        let json_str = serde_json::to_string(&quote_to_save)
            .map_err(|e| Self::make_error(format!("JSON serialization error: {}", e)))?;
        drop(store
            .put(json_str.as_str())
            .with_key(quote_to_save.id.as_str())
            .without_key_type()
            .build()
            .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        Ok(())
    }
    async fn get_mint_quote(&self, quote_id: &str) -> Result<Option<MintQuote>, database::Error> {
        self.get_value(STORE_MINT_QUOTES, quote_id).await
    }
    async fn get_mint_quotes(&self) -> Result<Vec<MintQuote>, database::Error> {
        self.get_all_values(STORE_MINT_QUOTES).await
    }
    async fn remove_mint_quote(&self, quote_id: &str) -> Result<(), database::Error> {
        log::debug!("Removing mint quote: {}", quote_id);
        self.delete_value(STORE_MINT_QUOTES, quote_id).await
    }
    /// Version-checked upsert mirroring cdk-redb: re-adding with the stored
    /// version bumps it; adding with a stale version fails with
    /// `ConcurrentUpdate`. Both quote types carry a pub `version`.
    async fn add_melt_quote(&self, quote: MeltQuote) -> Result<(), database::Error> {
        let tx = self
            .db
            .transaction(STORE_MELT_QUOTES)
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(STORE_MELT_QUOTES)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let existing: Option<MeltQuote> = match store
            .get::<JsValue, _, _>(quote.id.as_str())
            .await
            .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
        {
            Some(v) => {
                let s = v.as_string().ok_or_else(|| {
                    Self::make_error("Corrupt melt quote: value is not a string".to_string())
                })?;
                Some(serde_json::from_str(&s).map_err(|e| {
                    Self::make_error(format!("Corrupt melt quote JSON for {}: {e}", quote.id))
                })?)
            }
            None => None,
        };
        let mut quote_to_save = quote;
        if let Some(existing) = existing {
            if existing.version != quote_to_save.version {
                return Err(database::Error::ConcurrentUpdate);
            }
            // CDK PR #2831: preserve an existing payment preimage when a later
            // status update omits `payment_proof`.
            if quote_to_save.payment_proof.is_none() {
                quote_to_save.payment_proof = existing.payment_proof;
            }
            quote_to_save.version = quote_to_save.version.wrapping_add(1);
        }
        let json_str = serde_json::to_string(&quote_to_save)
            .map_err(|e| Self::make_error(format!("JSON serialization error: {}", e)))?;
        drop(store
            .put(json_str.as_str())
            .with_key(quote_to_save.id.as_str())
            .without_key_type()
            .build()
            .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        Ok(())
    }
    async fn get_melt_quote(&self, quote_id: &str) -> Result<Option<MeltQuote>, database::Error> {
        self.get_value(STORE_MELT_QUOTES, quote_id).await
    }
    async fn get_melt_quotes(&self) -> Result<Vec<MeltQuote>, database::Error> {
        self.get_all_values(STORE_MELT_QUOTES).await
    }
    async fn remove_melt_quote(&self, quote_id: &str) -> Result<(), database::Error> {
        log::debug!("Removing melt quote: {}", quote_id);
        self.delete_value(STORE_MELT_QUOTES, quote_id).await
    }
    async fn add_keys(&self, keyset: KeySet) -> Result<(), database::Error> {
        keyset.verify_id()?;
        let key = keyset.id.to_string();
        let short_id = u32::from(keyset.id);
        let tx = self
            .db
            .transaction([STORE_KEYS, STORE_KEYSET_BY_ID])
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let keys_store = tx
            .object_store(STORE_KEYS)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let keyset_by_id_store = tx
            .object_store(STORE_KEYSET_BY_ID)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;

        // Parity with cdk-redb: reject duplicate entries for the same keyset ID
        // as well as any distinct ID whose NUT-13 truncated u32 index collides
        // in STORE_KEYS or STORE_KEYSET_BY_ID.
        if keys_store
            .get::<JsValue, _, _>(key.as_str())
            .await
            .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
            .is_some()
        {
            drop(keyset_by_id_store);
            drop(keys_store);
            let _ = tx.abort().await;
            return Err(database::Error::Duplicate);
        }

        let existing_key_ids: Vec<JsValue> = keys_store
            .get_all_keys::<JsValue>()
            .build()
            .map_err(|e| Self::make_error(format!("Get all keys error: {:?}", e)))?
            .await
            .map_err(|e| Self::make_error(format!("Get all keys await error: {:?}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| Self::make_error(format!("Key decode error: {:?}", e)))?;
        for existing_key in existing_key_ids {
            if let Some(s) = existing_key.as_string()
                && let Ok(existing_id) = Id::from_str(&s)
                && u32::from(existing_id) == short_id
                && existing_id != keyset.id
            {
                log::warn!(
                    "NUT-13 u32 keyset ID collision in add_keys: incoming {} collides with stored key {} (u32={})",
                    keyset.id,
                    existing_id,
                    short_id
                );
                drop(keyset_by_id_store);
                drop(keys_store);
                let _ = tx.abort().await;
                return Err(database::Error::Duplicate);
            }
        }

        let existing_keyset_ids: Vec<JsValue> = keyset_by_id_store
            .get_all_keys::<JsValue>()
            .build()
            .map_err(|e| Self::make_error(format!("Get all keys error: {:?}", e)))?
            .await
            .map_err(|e| Self::make_error(format!("Get all keys await error: {:?}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| Self::make_error(format!("Key decode error: {:?}", e)))?;
        for existing_key in existing_keyset_ids {
            if let Some(s) = existing_key.as_string()
                && let Ok(existing_id) = Id::from_str(&s)
                && u32::from(existing_id) == short_id
                && existing_id != keyset.id
            {
                log::warn!(
                    "NUT-13 u32 keyset ID collision in add_keys: incoming {} collides with stored keyset {} (u32={})",
                    keyset.id,
                    existing_id,
                    short_id
                );
                drop(keyset_by_id_store);
                drop(keys_store);
                let _ = tx.abort().await;
                return Err(database::Error::Duplicate);
            }
        }

        let json_str = serde_json::to_string(&keyset.keys)
            .map_err(|e| Self::make_error(format!("JSON serialization error: {}", e)))?;
        drop(
            keys_store
                .put(json_str.as_str())
                .with_key(key.as_str())
                .without_key_type()
                .build()
                .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?,
        );
        drop(keyset_by_id_store);
        drop(keys_store);
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        Ok(())
    }
    async fn get_keys(&self, id: &Id) -> Result<Option<Keys>, database::Error> {
        let key = id.to_string();
        self.get_value(STORE_KEYS, &key).await
    }
    async fn remove_keys(&self, id: &Id) -> Result<(), database::Error> {
        let key = id.to_string();
        self.delete_value(STORE_KEYS, &key).await
    }
    async fn increment_keyset_counter(
        &self,
        keyset_id: &Id,
        count: u32,
    ) -> Result<u32, database::Error> {
        log::debug!(
            "Incrementing counter for keyset: {} by {}",
            keyset_id,
            count
        );
        let tx = self
            .db
            .transaction(STORE_KEYSET_COUNTERS)
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(STORE_KEYSET_COUNTERS)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let key = keyset_id.to_string();
        let value_opt = store
            .get::<JsValue, _, _>(key.as_str())
            .await
            .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?;
        let current: u32 = if let Some(value) = value_opt {
            let num = value.as_f64().ok_or_else(|| {
                Self::make_error(format!(
                    "Corrupt keyset counter for {}: expected numeric value, got {:?}",
                    key, value
                ))
            })?;
            if !num.is_finite() || num < 0.0 || num > u32::MAX as f64 || num.fract() != 0.0 {
                return Err(Self::make_error(format!(
                    "Corrupt keyset counter for {}: invalid number {}",
                    key, num
                )));
            }
            num as u32
        } else {
            0
        };
        let new_value = current
            .checked_add(count)
            .ok_or(database::Error::AmountOverflow)?;
        drop(store
            .put(new_value as f64)
            .with_key(key.as_str())
            .without_key_type()
            .build()
            .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        log::info!(
            "Counter for keyset {} incremented: {} → {}",
            keyset_id,
            current,
            new_value
        );
        Ok(new_value)
    }
    /// Namespaced derivation counter (cdk 0.18 `WalletDatabase` addition).
    ///
    /// Mirrors cdk-redb semantics exactly: 0-based (a fresh namespace with
    /// `count = 0` inserts and returns 0), and the read-modify-write happens
    /// inside a single IndexedDB transaction so concurrent callers serialize
    /// on the transaction's store-level locking.
    async fn increment_derivation_counter(
        &self,
        namespace: &str,
        count: u32,
    ) -> Result<u32, database::Error> {
        log::debug!(
            "Incrementing derivation counter for namespace: {} by {}",
            namespace,
            count
        );
        let tx = self
            .db
            .transaction(STORE_DERIVATION_COUNTERS)
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(STORE_DERIVATION_COUNTERS)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let value_opt = store
            .get::<JsValue, _, _>(namespace)
            .await
            .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?;
        let current: u32 = if let Some(value) = value_opt {
            let num = value.as_f64().ok_or_else(|| {
                Self::make_error(format!(
                    "Corrupt derivation counter for {}: expected numeric value, got {:?}",
                    namespace, value
                ))
            })?;
            if !num.is_finite() || num < 0.0 || num > u32::MAX as f64 || num.fract() != 0.0 {
                return Err(Self::make_error(format!(
                    "Corrupt derivation counter for {}: invalid number {}",
                    namespace, num
                )));
            }
            num as u32
        } else {
            0
        };
        let new_value = current
            .checked_add(count)
            .ok_or(database::Error::AmountOverflow)?;
        drop(store
            .put(new_value as f64)
            .with_key(namespace)
            .without_key_type()
            .build()
            .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        log::debug!(
            "Derivation counter for {} incremented: {} → {}",
            namespace,
            current,
            new_value
        );
        Ok(new_value)
    }
    async fn update_proofs(
        &self,
        added: Vec<ProofInfo>,
        removed_ys: Vec<CashuPublicKey>,
    ) -> Result<(), database::Error> {
        let tx = self
            .db
            .transaction(STORE_PROOFS)
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(STORE_PROOFS)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        for mut proof_info in added {
            let key = proof_info.y.to_string();
            // The derivation index is immutable: an upsert carrying None
            // (legacy or reconstructed metadata) must not erase a stored
            // index — mirrors cdk-redb's update_proofs.
            if proof_info.derivation_index.is_none() {
                let stored: Option<ProofInfo> = match store
                    .get::<JsValue, _, _>(key.as_str())
                    .await
                    .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
                {
                    Some(v) => {
                        let s = v.as_string().ok_or_else(|| {
                            Self::make_error("Corrupt proof row: value is not a string".to_string())
                        })?;
                        Some(serde_json::from_str(&s).map_err(|e| {
                            Self::make_error(format!("Corrupt proof JSON for {key}: {e}"))
                        })?)
                    }
                    None => None,
                };
                if let Some(stored) = stored {
                    proof_info.derivation_index = stored.derivation_index;
                }
            }
            let json_str = serde_json::to_string(&proof_info)
                .map_err(|e| Self::make_error(format!("JSON serialization error: {}", e)))?;
            drop(store
                .put(json_str.as_str())
                .with_key(key.as_str())
                .without_key_type()
                .build()
                .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
        }
        for y in removed_ys {
            let key = y.to_string();
            drop(store
                .delete(key.as_str())
                .build()
                .map_err(|e| Self::make_error(format!("Delete error: {:?}", e)))?);
        }
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        Ok(())
    }
    async fn get_proofs(
        &self,
        mint_url: Option<MintUrl>,
        unit: Option<CurrencyUnit>,
        state: Option<Vec<State>>,
        spending_conditions: Option<Vec<SpendingConditions>>,
    ) -> Result<Vec<ProofInfo>, database::Error> {
        let all_proofs: Vec<ProofInfo> = self.get_all_values(STORE_PROOFS).await?;
        // Delegate to CDK's canonical `ProofInfo::matches_conditions` so edge
        // cases like `spending_conditions == Some(vec![])` (bearer-only
        // selection in `SendSaga`) match `cdk-redb` identically.
        let filtered: Vec<ProofInfo> = all_proofs
            .into_iter()
            .filter(|proof_info| {
                proof_info.matches_conditions(&mint_url, &unit, &state, &spending_conditions)
            })
            .collect();
        Ok(filtered)
    }
    async fn get_balance(
        &self,
        mint_url: Option<MintUrl>,
        unit: Option<CurrencyUnit>,
        state: Option<Vec<State>>,
    ) -> Result<u64, database::Error> {
        let proofs = self.get_proofs(mint_url, unit, state, None).await?;
        let total = proofs
            .iter()
            .try_fold(0u64, |acc, p| acc.checked_add(u64::from(p.proof.amount)))
            .ok_or(database::Error::AmountOverflow)?;
        Ok(total)
    }
    async fn update_proofs_state(
        &self,
        ys: Vec<CashuPublicKey>,
        state: State,
    ) -> Result<(), database::Error> {
        let tx = self
            .db
            .transaction(STORE_PROOFS)
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(STORE_PROOFS)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        for y in ys {
            let key = y.to_string();
            let value_opt = store
                .get::<JsValue, _, _>(key.as_str())
                .await
                .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?;
            let Some(value) = value_opt else {
                drop(store);
                let _ = tx.abort().await;
                return Err(database::Error::ProofNotFound);
            };
            let json_str = value
                .as_string()
                .ok_or_else(|| Self::make_error("Value is not a string".to_string()))?;
            let mut proof_info: ProofInfo = serde_json::from_str(&json_str)
                .map_err(|e| Self::make_error(format!("JSON deserialization error: {}", e)))?;
            proof_info.state = state;
            let updated_json = serde_json::to_string(&proof_info)
                .map_err(|e| Self::make_error(format!("JSON serialization error: {}", e)))?;
            drop(store
                .put(updated_json.as_str())
                .with_key(key.as_str())
                .without_key_type()
                .build()
                .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
        }
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        Ok(())
    }
    async fn add_transaction(&self, transaction: Transaction) -> Result<(), database::Error> {
        let key = transaction.id().to_string();
        self.put_value(STORE_TRANSACTIONS, &key, &transaction).await
    }
    async fn get_transaction(
        &self,
        transaction_id: TransactionId,
    ) -> Result<Option<Transaction>, database::Error> {
        let key = transaction_id.to_string();
        self.get_value(STORE_TRANSACTIONS, &key).await
    }
    async fn list_transactions(
        &self,
        mint_url: Option<MintUrl>,
        direction: Option<TransactionDirection>,
        unit: Option<CurrencyUnit>,
    ) -> Result<Vec<Transaction>, database::Error> {
        let all_transactions: Vec<Transaction> = self.get_all_values(STORE_TRANSACTIONS).await?;
        let filtered: Vec<Transaction> = all_transactions
            .into_iter()
            .filter(|transaction| transaction.matches_conditions(&mint_url, &direction, &unit))
            .collect();
        Ok(filtered)
    }
    async fn remove_transaction(
        &self,
        transaction_id: TransactionId,
    ) -> Result<(), database::Error> {
        let key = transaction_id.to_string();
        self.delete_value(STORE_TRANSACTIONS, &key).await
    }
    async fn get_unissued_mint_quotes(&self) -> Result<Vec<MintQuote>, database::Error> {
        // CDK PR #2814: retain unpaid/unissued quotes, partially-issued quotes
        // (`amount_paid > amount_issued`), and all non-BOLT11 quotes (BOLT12,
        // NUT-30 on-chain deposits, custom methods) that may accept multiple payments.
        let all: Vec<MintQuote> = self.get_all_values(STORE_MINT_QUOTES).await?;
        Ok(all
            .into_iter()
            .filter(|q| {
                q.amount_issued == cdk_common::Amount::ZERO
                    || q.amount_paid > q.amount_issued
                    || !q.payment_method.is_bolt11()
            })
            .collect())
    }
    async fn get_proofs_by_ys(
        &self,
        ys: Vec<CashuPublicKey>,
    ) -> Result<Vec<ProofInfo>, database::Error> {
        if ys.is_empty() {
            return Ok(Vec::new());
        }
        let tx = self
            .db
            .transaction(STORE_PROOFS)
            .with_mode(TransactionMode::Readonly)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(STORE_PROOFS)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let mut results = Vec::with_capacity(ys.len());
        for y in ys {
            let key = y.to_string();
            if let Some(val) = store
                .get::<JsValue, _, _>(key.as_str())
                .await
                .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
                && !val.is_undefined()
                && !val.is_null()
            {
                let json_str = val.as_string().ok_or_else(|| {
                    Self::make_error(format!("Corrupt proof row for {key}: not a string"))
                })?;
                let proof_info: ProofInfo = serde_json::from_str(&json_str)
                    .map_err(|e| Self::make_error(format!("Corrupt proof JSON for {key}: {e}")))?;
                results.push(proof_info);
            }
        }
        Ok(results)
    }
    async fn add_saga(&self, saga: WalletSaga) -> Result<(), database::Error> {
        let key = saga.id.to_string();
        self.put_value(STORE_SAGAS, &key, &saga).await
    }
    async fn get_saga(&self, id: &uuid::Uuid) -> Result<Option<WalletSaga>, database::Error> {
        let key = id.to_string();
        self.get_value(STORE_SAGAS, &key).await
    }
    async fn update_saga(&self, saga: WalletSaga) -> Result<bool, database::Error> {
        let tx = self
            .db
            .transaction(STORE_SAGAS)
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(STORE_SAGAS)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let key = saga.id.to_string();
        let existing_opt = store
            .get::<JsValue, _, _>(key.as_str())
            .await
            .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?;
        match existing_opt {
            Some(existing_val) => {
                let json_str = existing_val
                    .as_string()
                    .ok_or_else(|| Self::make_error("Saga value is not a string".to_string()))?;
                let old: WalletSaga = serde_json::from_str(&json_str)
                    .map_err(|e| Self::make_error(format!("JSON deserialization error: {}", e)))?;
                // Match cdk-redb: caller already incremented saga.version, so compare
                // against `saga.version.saturating_sub(1)` without overflowing `old.version + 1`.
                let expected_version = saga.version.saturating_sub(1);
                if old.version != expected_version {
                    return Ok(false);
                }
                let saga_json = serde_json::to_string(&saga)
                    .map_err(|e| Self::make_error(format!("JSON serialization error: {}", e)))?;
                drop(store
                    .put(saga_json.as_str())
                    .with_key(key.as_str())
                    .without_key_type()
                    .build()
                    .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
                tx.commit()
                    .await
                    .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
                Ok(true)
            }
            None => Ok(false),
        }
    }
    async fn delete_saga(&self, id: &uuid::Uuid) -> Result<(), database::Error> {
        let key = id.to_string();
        self.delete_value(STORE_SAGAS, &key).await
    }
    async fn get_incomplete_sagas(&self) -> Result<Vec<WalletSaga>, database::Error> {
        let mut all: Vec<WalletSaga> = self.get_all_values(STORE_SAGAS).await?;
        all.sort_compact_by_key(|s| s.created_at);
        Ok(all)
    }
    async fn reserve_proofs(
        &self,
        ys: Vec<CashuPublicKey>,
        operation_id: &uuid::Uuid,
    ) -> Result<(), database::Error> {
        // Mirror cdk-redb: reservation state lives on the proof row itself
        // (State::Reserved + used_by_operation), so `get_proofs` state
        // filters and crash-recovery sweeps see it.
        //
        // All reads/validations happen before the first write, and any error
        // aborts the transaction explicitly (and indexed_db_futures 0.6 also
        // rolls back uncommitted transactions on drop).
        let tx = self
            .db
            .transaction(STORE_PROOFS)
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(STORE_PROOFS)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let mut to_write: Vec<ProofInfo> = Vec::with_capacity(ys.len());
        let mut seen_ys: std::collections::HashSet<CashuPublicKey> =
            std::collections::HashSet::with_capacity(ys.len());
        for y in &ys {
            if !seen_ys.insert(*y) {
                drop(store);
                let _ = tx.abort().await;
                return Err(database::Error::ProofNotUnspent);
            }
            let key = y.to_string();
            let stored: Option<ProofInfo> = match store
                .get::<JsValue, _, _>(key.as_str())
                .await
                .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
            {
                Some(v) => {
                    let Some(s) = v.as_string() else {
                        drop(store);
                        let _ = tx.abort().await;
                        return Err(Self::make_error(
                            "Corrupt proof row during reserve_proofs: value is not a string"
                                .to_string(),
                        ));
                    };
                    match serde_json::from_str(&s) {
                        Ok(p) => Some(p),
                        Err(e) => {
                            drop(store);
                            let _ = tx.abort().await;
                            return Err(Self::make_error(format!(
                                "Corrupt proof JSON during reserve_proofs for {key}: {e}"
                            )));
                        }
                    }
                }
                None => None,
            };
            let Some(mut proof) = stored else {
                drop(store);
                let _ = tx.abort().await;
                return Err(database::Error::ProofNotUnspent);
            };
            if proof.state != State::Unspent {
                drop(store);
                let _ = tx.abort().await;
                return Err(database::Error::ProofNotUnspent);
            }
            proof.state = State::Reserved;
            proof.used_by_operation = Some(*operation_id);
            to_write.push(proof);
        }
        for proof in to_write {
            let key = proof.y.to_string();
            let json_str = serde_json::to_string(&proof)
                .map_err(|e| Self::make_error(format!("JSON serialization error: {}", e)))?;
            drop(store
                .put(json_str.as_str())
                .with_key(key.as_str())
                .without_key_type()
                .build()
                .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
        }
        drop(store);
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        Ok(())
    }
    async fn release_proofs(&self, operation_id: &uuid::Uuid) -> Result<(), database::Error> {
        // Release every proof still held by this operation back to Unspent —
        // but never touch proofs that progressed to a terminal state (Spent
        // stays Spent), mirroring cdk-redb.
        let tx = self
            .db
            .transaction(STORE_PROOFS)
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(STORE_PROOFS)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let raw_values = store
            .get_all::<JsValue>()
            .await
            .map_err(|e| Self::make_error(format!("GetAll error: {:?}", e)))?;
        let mut all: Vec<ProofInfo> = Vec::new();
        for val_res in raw_values {
            let val = match val_res {
                Ok(v) => v,
                Err(e) => {
                    drop(store);
                    let _ = tx.abort().await;
                    return Err(Self::make_error(format!(
                        "GetAll item error during release_proofs: {:?}",
                        e
                    )));
                }
            };
            let Some(json_str) = val.as_string() else {
                drop(store);
                let _ = tx.abort().await;
                return Err(Self::make_error(
                    "Corrupt proof row during release_proofs: value is not a string".to_string(),
                ));
            };
            let proof: ProofInfo = match serde_json::from_str(&json_str) {
                Ok(p) => p,
                Err(e) => {
                    drop(store);
                    let _ = tx.abort().await;
                    return Err(Self::make_error(format!(
                        "Corrupt proof JSON during release_proofs: {e}"
                    )));
                }
            };
            all.push(proof);
        }
        for mut proof in all {
            if proof.used_by_operation == Some(*operation_id)
                && matches!(proof.state, State::Reserved | State::Pending)
            {
                proof.state = State::Unspent;
                proof.used_by_operation = None;
                let key = proof.y.to_string();
                let json_str = serde_json::to_string(&proof)
                    .map_err(|e| Self::make_error(format!("JSON serialization error: {}", e)))?;
                drop(store
                    .put(json_str.as_str())
                    .with_key(key.as_str())
                    .without_key_type()
                    .build()
                    .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
            }
        }
        drop(store);
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        Ok(())
    }
    async fn get_reserved_proofs(
        &self,
        operation_id: &uuid::Uuid,
    ) -> Result<Vec<ProofInfo>, database::Error> {
        let all: Vec<ProofInfo> = self.get_all_values(STORE_PROOFS).await?;
        Ok(all
            .into_iter()
            .filter(|p| p.used_by_operation == Some(*operation_id))
            .collect())
    }
    async fn reserve_melt_quote(
        &self,
        quote_id: &str,
        operation_id: &uuid::Uuid,
    ) -> Result<(), database::Error> {
        self.reserve_quote(STORE_MELT_QUOTES, quote_id, operation_id)
            .await
    }
    async fn release_melt_quote(&self, operation_id: &uuid::Uuid) -> Result<(), database::Error> {
        self.release_quote(STORE_MELT_QUOTES, operation_id).await
    }
    async fn reserve_mint_quote(
        &self,
        quote_id: &str,
        operation_id: &uuid::Uuid,
    ) -> Result<(), database::Error> {
        self.reserve_quote(STORE_MINT_QUOTES, quote_id, operation_id)
            .await
    }
    async fn release_mint_quote(&self, operation_id: &uuid::Uuid) -> Result<(), database::Error> {
        self.release_quote(STORE_MINT_QUOTES, operation_id).await
    }
    async fn kv_read(
        &self,
        primary_namespace: &str,
        secondary_namespace: &str,
        key: &str,
    ) -> Result<Option<Vec<u8>>, database::Error> {
        use base64::Engine as _;
        database::validate_kvstore_params(primary_namespace, secondary_namespace, Some(key))?;
        let encoded_key = serde_json::to_string(&(primary_namespace, secondary_namespace, key))
            .map_err(|e| Self::make_error(format!("KV key encode error: {}", e)))?;
        let raw = match self.get_value::<String>(STORE_KV, &encoded_key).await? {
            Some(v) => Some(v),
            None => {
                // Backward compatibility for pre-migration colon-joined keys
                let legacy_key = format!("{}:{}:{}", primary_namespace, secondary_namespace, key);
                self.get_value::<String>(STORE_KV, &legacy_key).await?
            }
        };
        match raw {
            None => Ok(None),
            Some(s) => {
                if let Some(b64) = s.strip_prefix("b64:") {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .map_err(|e| Self::make_error(format!("KV base64 decode error: {}", e)))?;
                    Ok(Some(bytes))
                } else {
                    Ok(Some(s.into_bytes()))
                }
            }
        }
    }
    async fn kv_list(
        &self,
        primary_namespace: &str,
        secondary_namespace: &str,
    ) -> Result<Vec<String>, database::Error> {
        database::validate_kvstore_params(primary_namespace, secondary_namespace, None)?;
        let all: Vec<(String, String)> = self.get_all_key_values(STORE_KV).await?;
        let legacy_prefix = format!("{}:{}:", primary_namespace, secondary_namespace);
        let mut out = std::collections::BTreeSet::new();
        for (k, _) in all {
            if let Ok((p, s, key)) = serde_json::from_str::<(String, String, String)>(&k)
                && p == primary_namespace && s == secondary_namespace {
                    out.insert(key);
                    continue;
                }
            if let Some(rest) = k.strip_prefix(&legacy_prefix) {
                out.insert(rest.to_string());
            }
        }
        Ok(out.into_iter().collect())
    }
    async fn kv_write(
        &self,
        primary_namespace: &str,
        secondary_namespace: &str,
        key: &str,
        value: &[u8],
    ) -> Result<(), database::Error> {
        use base64::Engine as _;
        database::validate_kvstore_params(primary_namespace, secondary_namespace, Some(key))?;
        let encoded_key = serde_json::to_string(&(primary_namespace, secondary_namespace, key))
            .map_err(|e| Self::make_error(format!("KV key encode error: {}", e)))?;
        let val_str = format!(
            "b64:{}",
            base64::engine::general_purpose::STANDARD.encode(value)
        );
        self.put_value(STORE_KV, &encoded_key, &val_str).await
    }
    async fn kv_remove(
        &self,
        primary_namespace: &str,
        secondary_namespace: &str,
        key: &str,
    ) -> Result<(), database::Error> {
        database::validate_kvstore_params(primary_namespace, secondary_namespace, Some(key))?;
        let encoded_key = serde_json::to_string(&(primary_namespace, secondary_namespace, key))
            .map_err(|e| Self::make_error(format!("KV key encode error: {}", e)))?;
        self.delete_value(STORE_KV, &encoded_key).await?;
        let legacy_key = format!("{}:{}:{}", primary_namespace, secondary_namespace, key);
        let _ = self.delete_value(STORE_KV, &legacy_key).await;
        Ok(())
    }
    async fn add_p2pk_key(
        &self,
        pubkey: &CashuPublicKey,
        derivation_path: DerivationPath,
        derivation_index: u32,
    ) -> Result<(), database::Error> {
        let now = crate::now_secs();
        let signing_key = P2PKSigningKey {
            pubkey: *pubkey,
            derivation_path,
            derivation_index,
            created_time: now,
        };
        let key = pubkey.to_string();
        self.put_value(STORE_P2PK_KEYS, &key, &signing_key).await
    }
    async fn get_p2pk_key(
        &self,
        pubkey: &CashuPublicKey,
    ) -> Result<Option<P2PKSigningKey>, database::Error> {
        let key = pubkey.to_string();
        self.get_value(STORE_P2PK_KEYS, &key).await
    }
    async fn list_p2pk_keys(&self) -> Result<Vec<P2PKSigningKey>, database::Error> {
        self.get_all_values(STORE_P2PK_KEYS).await
    }
    async fn latest_p2pk(&self) -> Result<Option<P2PKSigningKey>, database::Error> {
        let all: Vec<P2PKSigningKey> = self.get_all_values(STORE_P2PK_KEYS).await?;
        Ok(all.into_iter().max_by_key(|k| k.derivation_index))
    }
}

impl IndexedDbDatabase {
    /// Mark a quote as in use by an operation (mirrors cdk-redb): the
    /// reservation lives on the quote row (`used_by_operation`), an unknown
    /// quote errors with `UnknownQuote`, a double-reserve with
    /// `QuoteAlreadyInUse`. Works for both mint and melt quote stores.
    async fn reserve_quote(
        &self,
        store_name: &str,
        quote_id: &str,
        operation_id: &uuid::Uuid,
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
        let existing: Option<serde_json::Value> = match store
            .get::<JsValue, _, _>(quote_id)
            .await
            .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
        {
            Some(v) => {
                let Some(s) = v.as_string() else {
                    drop(store);
                    let _ = tx.abort().await;
                    return Err(Self::make_error(
                        "Corrupt quote row during reserve_quote: value is not a string".to_string(),
                    ));
                };
                match serde_json::from_str(&s) {
                    Ok(parsed) => Some(parsed),
                    Err(e) => {
                        drop(store);
                        let _ = tx.abort().await;
                        return Err(Self::make_error(format!(
                            "Corrupt quote JSON during reserve_quote for {quote_id}: {e}"
                        )));
                    }
                }
            }
            None => None,
        };
        let Some(mut quote) = existing else {
            return Err(database::Error::UnknownQuote);
        };
        let already = quote
            .get("used_by_operation")
            .map(|v| !v.is_null())
            .unwrap_or(false);
        if already {
            return Err(database::Error::QuoteAlreadyInUse);
        }
        if let Some(map) = quote.as_object_mut() {
            map.insert(
                "used_by_operation".to_string(),
                serde_json::Value::from(operation_id.to_string()),
            );
        }
        let json_str = quote.to_string();
        drop(store
            .put(json_str.as_str())
            .with_key(quote_id)
            .without_key_type()
            .build()
            .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
        drop(store);
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        Ok(())
    }
    /// Clear `used_by_operation` from every quote still held by the
    /// operation (quotes carry their own `id`, so values re-key themselves).
    async fn release_quote(
        &self,
        store_name: &str,
        operation_id: &uuid::Uuid,
    ) -> Result<(), database::Error> {
        let op = operation_id.to_string();
        let tx = self
            .db
            .transaction(store_name)
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(store_name)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let raw_values = store
            .get_all::<JsValue>()
            .await
            .map_err(|e| Self::make_error(format!("GetAll error: {:?}", e)))?;
        let mut all: Vec<serde_json::Value> = Vec::new();
        for val_res in raw_values {
            let val = match val_res {
                Ok(v) => v,
                Err(e) => {
                    drop(store);
                    let _ = tx.abort().await;
                    return Err(Self::make_error(format!(
                        "GetAll item error during release_quote({store_name}): {:?}",
                        e
                    )));
                }
            };
            let Some(json_str) = val.as_string() else {
                drop(store);
                let _ = tx.abort().await;
                return Err(Self::make_error(format!(
                    "Corrupt quote row during release_quote({store_name}): value is not a string"
                )));
            };
            let quote: serde_json::Value = match serde_json::from_str(&json_str) {
                Ok(q) => q,
                Err(e) => {
                    drop(store);
                    let _ = tx.abort().await;
                    return Err(Self::make_error(format!(
                        "Corrupt quote JSON during release_quote({store_name}): {e}"
                    )));
                }
            };
            all.push(quote);
        }
        for mut quote in all {
            let held = quote
                .get("used_by_operation")
                .and_then(|v| v.as_str())
                .map(|s| s == op)
                .unwrap_or(false);
            if !held {
                continue;
            }
            if let Some(map) = quote.as_object_mut() {
                map.insert("used_by_operation".to_string(), serde_json::Value::Null);
            }
            let id = quote
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| Self::make_error("quote row missing id".to_string()))?
                .to_string();
            let json_str = quote.to_string();
            drop(store
                .put(json_str.as_str())
                .with_key(id.as_str())
                .without_key_type()
                .build()
                .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
        }
        drop(store);
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn put_corrupt_json_for_test(
        &self,
        store_name: &str,
        key: &str,
    ) -> Result<(), database::Error> {
        self.put_raw_string(store_name, key, "{not valid json").await
    }

    #[cfg(test)]
    pub(crate) async fn put_raw_keys_entry_for_test(
        &self,
        keyset_id: &Id,
    ) -> Result<(), database::Error> {
        self.put_raw_string(STORE_KEYS, &keyset_id.to_string(), "{}")
            .await
    }
}
