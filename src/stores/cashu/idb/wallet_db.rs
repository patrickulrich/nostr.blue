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
                let all_values = get_all_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all await error: {:?}", e)))?;
                let all_keys = get_all_keys_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all keys await error: {:?}", e)))?;
                let mut migrated_count = 0;
                for (key, value) in all_keys.flatten().zip(all_values.flatten()) {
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
                let all_values = get_all_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all await error: {:?}", e)))?;
                let all_keys = get_all_keys_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all keys await error: {:?}", e)))?;
                let mut migrated_count = 0;
                for (key, value) in all_keys.flatten().zip(all_values.flatten()) {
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
                let all_values = get_all_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all await error: {:?}", e)))?;
                let all_keys = get_all_keys_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all keys await error: {:?}", e)))?;
                let mut migrated_count = 0;
                for (key, value) in all_keys.flatten().zip(all_values.flatten()) {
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
                let all_values = get_all_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all await error: {:?}", e)))?;
                let all_keys = get_all_keys_request
                    .await
                    .map_err(|e| Self::make_error(format!("Get all keys await error: {:?}", e)))?;
                let mut migrated_count = 0;
                for (key, value) in all_keys.flatten().zip(all_values.flatten()) {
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
        let tx = self
            .db
            .transaction([STORE_KEYSETS, STORE_KEYSET_BY_ID])
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let keysets_store = tx
            .object_store(STORE_KEYSETS)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let keyset_by_id_store = tx
            .object_store(STORE_KEYSET_BY_ID)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        let key = mint_url.to_string();
        let existing_keysets: Vec<KeySetInfo> = match keysets_store
            .get::<JsValue, _, _>(key.as_str())
            .await
            .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
            .and_then(|v| v.as_string())
        {
            Some(s) => serde_json::from_str(&s).unwrap_or_default(),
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
        self.get_value(STORE_KEYSETS, &key).await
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
        let existing: Option<MintQuote> = store
            .get::<JsValue, _, _>(quote.id.as_str())
            .await
            .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
            .and_then(|v| v.as_string())
            .and_then(|s| serde_json::from_str(&s).ok());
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
        let existing: Option<MeltQuote> = store
            .get::<JsValue, _, _>(quote.id.as_str())
            .await
            .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
            .and_then(|v| v.as_string())
            .and_then(|s| serde_json::from_str(&s).ok());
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
        let key = keyset.id.to_string();
        self.put_value(STORE_KEYS, &key, &keyset.keys).await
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
            value.as_f64().map(|f| f as u32).unwrap_or(0)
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
            value.as_f64().map(|f| f as u32).unwrap_or(0)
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
                let stored: Option<ProofInfo> = store
                    .get::<JsValue, _, _>(key.as_str())
                    .await
                    .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
                    .and_then(|v| v.as_string())
                    .and_then(|s| serde_json::from_str(&s).ok());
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
        let filtered: Vec<ProofInfo> = all_proofs
            .into_iter()
            .filter(|proof_info| {
                if let Some(ref filter_mint_url) = mint_url
                    && &proof_info.mint_url != filter_mint_url {
                        return false;
                    }
                if let Some(ref filter_unit) = unit
                    && &proof_info.unit != filter_unit {
                        return false;
                    }
                if let Some(ref states) = state
                    && !states.contains(&proof_info.state) {
                        return false;
                    }
                if let Some(ref filter_conditions) = spending_conditions {
                    match &proof_info.spending_condition {
                        Some(proof_condition) => {
                            if !filter_conditions.contains(proof_condition) {
                                return false;
                            }
                        }
                        None => {
                            return false;
                        }
                    }
                }
                true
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
        let total: u64 = proofs.iter().map(|p| u64::from(p.proof.amount)).sum();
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
            if let Some(value) = value_opt {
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
            .filter(|transaction| {
                if let Some(ref filter_mint_url) = mint_url
                    && &transaction.mint_url != filter_mint_url {
                        return false;
                    }
                if let Some(ref filter_direction) = direction
                    && &transaction.direction != filter_direction {
                        return false;
                    }
                if let Some(ref filter_unit) = unit
                    && &transaction.unit != filter_unit {
                        return false;
                    }
                true
            })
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
        let all: Vec<MintQuote> = self.get_all_values(STORE_MINT_QUOTES).await?;
        Ok(all
            .into_iter()
            .filter(|q| {
                q.amount_issued == cdk_common::Amount::ZERO
                    || q.payment_method == cdk_common::nuts::PaymentMethod::BOLT12
            })
            .collect())
    }
    async fn get_proofs_by_ys(
        &self,
        ys: Vec<CashuPublicKey>,
    ) -> Result<Vec<ProofInfo>, database::Error> {
        let all: Vec<ProofInfo> = self.get_all_values(STORE_PROOFS).await?;
        let y_strs: std::collections::HashSet<String> = ys.iter().map(|y| y.to_string()).collect();
        Ok(all
            .into_iter()
            .filter(|p| y_strs.contains(&p.y.to_string()))
            .collect())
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
                if saga.version != old.version + 1 {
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
        let all: Vec<WalletSaga> = self.get_all_values(STORE_SAGAS).await?;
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
        for y in &ys {
            let key = y.to_string();
            let stored: Option<ProofInfo> = store
                .get::<JsValue, _, _>(key.as_str())
                .await
                .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
                .and_then(|v| v.as_string())
                .and_then(|s| serde_json::from_str(&s).ok());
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
        let all: Vec<ProofInfo> = store
            .get_all::<JsValue>()
            .await
            .map_err(|e| Self::make_error(format!("GetAll error: {:?}", e)))?
            .flatten()
            .filter_map(|v| v.as_string())
            .filter_map(|s| serde_json::from_str(&s).ok())
            .collect();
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
        let now = crate::platform::timestamp::now_secs();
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
        Ok(all.into_iter().max_by_key(|k| k.created_time))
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
        let existing: Option<serde_json::Value> = store
            .get::<JsValue, _, _>(quote_id)
            .await
            .map_err(|e| Self::make_error(format!("Get error: {:?}", e)))?
            .and_then(|v| v.as_string())
            .and_then(|s| serde_json::from_str(&s).ok());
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
        let all: Vec<serde_json::Value> = store
            .get_all::<JsValue>()
            .await
            .map_err(|e| Self::make_error(format!("GetAll error: {:?}", e)))?
            .flatten()
            .filter_map(|v| v.as_string())
            .filter_map(|s| serde_json::from_str(&s).ok())
            .collect();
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
    /// Get current counter value for a keyset (NUT-13)
    ///
    /// Returns 0 if no counter exists for this keyset.
    pub async fn get_keyset_counter(&self, keyset_id: &Id) -> Result<u32, database::Error> {
        let tx = self
            .db
            .transaction(STORE_KEYSET_COUNTERS)
            .with_mode(TransactionMode::Readonly)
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
        let counter = if let Some(value) = value_opt {
            value.as_f64().map(|f| f as u32).unwrap_or(0)
        } else {
            0
        };
        Ok(counter)
    }
    /// Set counter value for a keyset (NUT-13 restore operations)
    ///
    /// Used when restoring from backup or after NUT-09 recovery.
    pub async fn set_keyset_counter(
        &self,
        keyset_id: &Id,
        value: u32,
    ) -> Result<(), database::Error> {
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
        drop(store
            .put(value as f64)
            .with_key(key.as_str())
            .without_key_type()
            .build()
            .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
        drop(store);
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        log::info!("Counter for keyset {} set to {}", keyset_id, value);
        Ok(())
    }
    /// Get all keyset counters (for backup)
    ///
    /// Returns a map of keyset_id -> counter value.
    pub async fn get_all_keyset_counters(&self) -> Result<HashMap<String, u32>, database::Error> {
        let tx = self
            .db
            .transaction(STORE_KEYSET_COUNTERS)
            .with_mode(TransactionMode::Readonly)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(STORE_KEYSET_COUNTERS)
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
        let mut counters = HashMap::new();
        for (key_js, value_js) in keys.flatten().zip(values.flatten()) {
            if let Some(key_str) = key_js.as_string() {
                let counter = value_js.as_f64().map(|f| f as u32).unwrap_or(0);
                counters.insert(key_str, counter);
            }
        }
        log::debug!("Loaded {} keyset counters", counters.len());
        Ok(counters)
    }
    /// Restore keyset counters from backup
    ///
    /// Used when restoring wallet from seed.
    pub async fn restore_keyset_counters(
        &self,
        counters: &HashMap<String, u32>,
    ) -> Result<(), database::Error> {
        let tx = self
            .db
            .transaction(STORE_KEYSET_COUNTERS)
            .with_mode(TransactionMode::Readwrite)
            .build()
            .map_err(|e| Self::make_error(format!("Transaction error: {:?}", e)))?;
        let store = tx
            .object_store(STORE_KEYSET_COUNTERS)
            .map_err(|e| Self::make_error(format!("Store error: {:?}", e)))?;
        for (keyset_id, counter) in counters {
            drop(store
                .put(*counter as f64)
                .with_key(keyset_id.as_str())
                .without_key_type()
                .build()
                .map_err(|e| Self::make_error(format!("Put error: {:?}", e)))?);
        }
        drop(store);
        tx.commit()
            .await
            .map_err(|e| Self::make_error(format!("Transaction commit error: {:?}", e)))?;
        log::info!("Restored {} keyset counters", counters.len());
        Ok(())
    }
}
