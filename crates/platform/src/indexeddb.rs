//! A key–value database in IndexedDB: string keys and string values, in
//! named object stores. A JSON document goes in a value through
//! [`IdbKvDb::put_json`] and comes back out through [`IdbKvDb::get_json`].
//!
//! There is none of it outside the browser: on native every call answers
//! `Err`, which the caller logs and shows — never a silent no-op that reads
//! as "nothing saved".

/// The result of an IndexedDB call: what went wrong, in words.
pub type IdbResult<T> = Result<T, String>;

#[cfg(feature = "web")]
pub use web::{IdbKvDb, Writing};

#[cfg(not(feature = "web"))]
pub use native::{IdbKvDb, Writing};

#[cfg(feature = "web")]
mod web {
    use super::IdbResult;
    use indexed_db_futures::prelude::*;
    use wasm_bindgen::JsValue;
    use web_sys::IdbTransactionMode;

    /// A key–value database in IndexedDB.
    #[derive(Debug)]
    pub struct IdbKvDb {
        db: IdbDatabase,
    }

    impl IdbKvDb {
        /// Open `name` at `version`, with `stores` as its object stores. A
        /// store that is missing when the database is first opened or
        /// upgraded is created; a store named in `obsolete` — one an earlier
        /// schema kept — is dropped, with what it held.
        pub async fn open(
            name: &str,
            version: u32,
            stores: &[&str],
            obsolete: &[&str],
        ) -> IdbResult<Self> {
            let created: Vec<String> = stores.iter().map(|store| store.to_string()).collect();
            let dropped: Vec<String> = obsolete.iter().map(|store| store.to_string()).collect();
            let what = format!("Failed to open the IndexedDB `{name}`");
            let mut request =
                IdbDatabase::open_u32(name, version).map_err(|e| format!("{what}: {e:?}"))?;
            request.set_on_upgrade_needed(Some(
                move |event: &IdbVersionChangeEvent| -> Result<(), JsValue> {
                    let db = event.db();
                    for store in &dropped {
                        if db.object_store_names().any(|existing| existing == *store) {
                            db.delete_object_store(store)?;
                        }
                    }
                    for store in &created {
                        if !db.object_store_names().any(|existing| existing == *store) {
                            db.create_object_store(store)?;
                        }
                    }
                    Ok(())
                },
            ));
            let db = request.await.map_err(|e| format!("{what}: {e:?}"))?;
            Ok(Self { db })
        }

        /// A transaction on `store`.
        fn transaction(&self, store: &str, mode: IdbTransactionMode) -> IdbResult<IdbTransaction<'_>> {
            self.db
                .transaction_on_one_with_mode(store, mode)
                .map_err(|e| format!("Failed to start a transaction on `{store}`: {e:?}"))
        }

        /// Finish a transaction: its error, if it had one.
        async fn finish(transaction: IdbTransaction<'_>, store: &str) -> IdbResult<()> {
            transaction
                .await
                .into_result()
                .map_err(|e| format!("The transaction on `{store}` failed: {e:?}"))
        }

        /// A write transaction over `stores`, open: queue puts and deletes
        /// on it — with nothing async between them, since IndexedDB
        /// commits a transaction once its requests go quiet — and commit it.
        pub fn writing(&self, stores: &[&str]) -> IdbResult<Writing<'_>> {
            let transaction = self
                .db
                .transaction_on_multi_with_mode(stores, IdbTransactionMode::Readwrite)
                .map_err(|e| format!("Failed to start a transaction on {}: {e:?}", stores.join(", ")))?;
            Ok(Writing { transaction })
        }

        /// The value under `key`, as it was put there.
        pub async fn get(&self, store: &str, key: &str) -> IdbResult<Option<String>> {
            Ok(self
                .get_js_value(store, key)
                .await?
                .and_then(|value| value.as_string()))
        }

        /// The raw structured-cloned JS value under `key` (e.g. a non-extractable
        /// WebCrypto `CryptoKey`).
        pub async fn get_js_value(&self, store: &str, key: &str) -> IdbResult<Option<JsValue>> {
            let what = format!("Failed to read `{key}` from `{store}`");
            let transaction = self.transaction(store, IdbTransactionMode::Readonly)?;
            let request = transaction
                .object_store(store)
                .map_err(|e| format!("{what}: {e:?}"))?
                .get(&JsValue::from_str(key))
                .map_err(|e| format!("{what}: {e:?}"))?;
            let value: Option<JsValue> = request.await.map_err(|e| format!("{what}: {e:?}"))?;
            Self::finish(transaction, store).await?;
            Ok(value)
        }

        /// The values under `keys`, each where it was found — read in one
        /// transaction.
        pub async fn get_many(&self, store: &str, keys: &[String]) -> IdbResult<Vec<(String, Option<String>)>> {
            let what = format!("Failed to read from `{store}`");
            let transaction = self.transaction(store, IdbTransactionMode::Readonly)?;
            let mut found = Vec::with_capacity(keys.len());
            for key in keys {
                let request = transaction
                    .object_store(store)
                    .map_err(|e| format!("{what}: {e:?}"))?
                    .get(&JsValue::from_str(key))
                    .map_err(|e| format!("{what}: {e:?}"))?;
                let value: Option<JsValue> = request.await.map_err(|e| format!("{what}: {e:?}"))?;
                found.push((key.clone(), value.and_then(|value| value.as_string())));
            }
            Self::finish(transaction, store).await?;
            Ok(found)
        }

        /// The document under `key`, as it was put there by [`Self::put_json`].
        pub async fn get_json<T: serde::de::DeserializeOwned>(&self, store: &str, key: &str) -> IdbResult<Option<T>> {
            self.get(store, key)
                .await?
                .map(|json| {
                    serde_json::from_str(&json).map_err(|e| {
                        format!("`{key}` in `{store}` is not the JSON it should be: {e}")
                    })
                })
                .transpose()
        }

        /// Put `value` under `key`, replacing what was there.
        pub async fn put(&self, store: &str, key: &str, value: &str) -> IdbResult<()> {
            let mut writing = self.writing(&[store])?;
            writing.put(store, key, value)?;
            writing.commit(store).await
        }

        /// Put a structured-cloned JS value under `key` (e.g. a non-extractable
        /// WebCrypto `CryptoKey`).
        pub async fn put_js_value(&self, store: &str, key: &str, value: &JsValue) -> IdbResult<()> {
            let mut writing = self.writing(&[store])?;
            writing.put_js_value(store, key, value)?;
            writing.commit(store).await
        }

        /// Put `value` under `key` as JSON, replacing what was there.
        pub async fn put_json<T: serde::Serialize + ?Sized>(&self, store: &str, key: &str, value: &T) -> IdbResult<()> {
            let json = serde_json::to_string(value)
                .map_err(|e| format!("Failed to serialize the value of `{key}` for `{store}`: {e}"))?;
            self.put(store, key, &json).await
        }

        /// Put each `(key, value)` of `entries` under one transaction.
        pub async fn put_many(&self, store: &str, entries: &[(&str, &str)]) -> IdbResult<()> {
            let mut writing = self.writing(&[store])?;
            for (key, value) in entries {
                writing.put(store, key, value)?;
            }
            writing.commit(store).await
        }

        /// Put each of `entries` — a key and a JSON value — under one
        /// transaction.
        pub async fn put_many_json<T: serde::Serialize>(
            &self,
            store: &str,
            entries: &[(&str, &T)],
        ) -> IdbResult<()> {
            // Serialized before the transaction opens: a failure writes nothing.
            let mut serialized = Vec::with_capacity(entries.len());
            for (key, value) in entries {
                let json = serde_json::to_string(value)
                    .map_err(|e| format!("Failed to serialize the value of `{key}` for `{store}`: {e}"))?;
                serialized.push((*key, json));
            }
            let entries: Vec<(&str, &str)> = serialized
                .iter()
                .map(|(key, json)| (*key, json.as_str()))
                .collect();
            self.put_many(store, &entries).await
        }

        /// Remove `key`; nothing happens when it is not there.
        pub async fn delete(&self, store: &str, key: &str) -> IdbResult<()> {
            let mut writing = self.writing(&[store])?;
            writing.delete(store, key)?;
            writing.commit(store).await
        }

        /// How many entries `store` holds.
        pub async fn count(&self, store: &str) -> IdbResult<u32> {
            let what = format!("Failed to count `{store}`");
            let transaction = self.transaction(store, IdbTransactionMode::Readonly)?;
            let request = transaction
                .object_store(store)
                .map_err(|e| format!("{what}: {e:?}"))?
                .count()
                .map_err(|e| format!("{what}: {e:?}"))?;
            let count = request.await.map_err(|e| format!("{what}: {e:?}"))?;
            Self::finish(transaction, store).await?;
            Ok(count)
        }

        /// Every key in `store`, in key order — and only the keys: the
        /// values stay where they are.
        pub async fn get_all_keys(&self, store: &str) -> IdbResult<Vec<String>> {
            let what = format!("Failed to list the keys of `{store}`");
            let transaction = self.transaction(store, IdbTransactionMode::Readonly)?;
            let request = transaction
                .object_store(store)
                .map_err(|e| format!("{what}: {e:?}"))?
                .get_all_keys()
                .map_err(|e| format!("{what}: {e:?}"))?;
            let keys: js_sys::Array = request.await.map_err(|e| format!("{what}: {e:?}"))?;
            Self::finish(transaction, store).await?;
            Ok(keys.iter().filter_map(|key| key.as_string()).collect())
        }

        /// Every `(key, value)` in `store`, in key order.
        pub async fn get_all(&self, store: &str) -> IdbResult<Vec<(String, String)>> {
            let what = format!("Failed to read everything in `{store}`");
            let transaction = self.transaction(store, IdbTransactionMode::Readonly)?;
            let keys_request = transaction
                .object_store(store)
                .map_err(|e| format!("{what}: {e:?}"))?
                .get_all_keys()
                .map_err(|e| format!("{what}: {e:?}"))?;
            let values_request = transaction
                .object_store(store)
                .map_err(|e| format!("{what}: {e:?}"))?
                .get_all()
                .map_err(|e| format!("{what}: {e:?}"))?;
            let keys: js_sys::Array = keys_request.await.map_err(|e| format!("{what}: {e:?}"))?;
            let values: js_sys::Array = values_request.await.map_err(|e| format!("{what}: {e:?}"))?;
            Self::finish(transaction, store).await?;
            // Both come in key order; a value that is not a string is skipped.
            Ok(keys
                .iter()
                .zip(values.iter())
                .filter_map(|(key, value)| Some((key.as_string()?, value.as_string()?)))
                .collect())
        }

        /// Every value in `store`, in key order, as the JSON that was put
        /// there.
        pub async fn get_all_json<T: serde::de::DeserializeOwned>(&self, store: &str) -> IdbResult<Vec<T>> {
            self.get_all(store)
                .await?
                .into_iter()
                .map(|(_, json)| {
                    serde_json::from_str(&json)
                        .map_err(|e| format!("A value in `{store}` is not the JSON it should be: {e}"))
                })
                .collect()
        }

        /// Remove everything in `stores`, under one transaction.
        pub async fn delete_all(&self, stores: &[&str]) -> IdbResult<()> {
            let mut writing = self.writing(stores)?;
            for store in stores {
                writing.clear(store)?;
            }
            writing.commit(&stores.join(", ")).await
        }
    }

    /// A write transaction over some of a database's stores, while it is
    /// open: [`IdbKvDb::writing`].
    pub struct Writing<'a> {
        transaction: IdbTransaction<'a>,
    }

    impl Writing<'_> {
        /// Queue a put of `value` under `key`.
        pub fn put(&mut self, store: &str, key: &str, value: &str) -> IdbResult<()> {
            self.put_js_value(store, key, &JsValue::from_str(value))
        }

        /// Queue a put of a structured-cloned JS value under `key`.
        pub fn put_js_value(&mut self, store: &str, key: &str, value: &JsValue) -> IdbResult<()> {
            self.transaction
                .object_store(store)
                .map_err(|e| format!("Failed to reach the store `{store}`: {e:?}"))?
                .put_key_val(&JsValue::from_str(key), value)
                .map_err(|e| format!("Failed to write `{key}` to `{store}`: {e:?}"))?;
            Ok(())
        }

        /// Queue a put of `value` under `key`, as JSON.
        pub fn put_json<T: serde::Serialize + ?Sized>(&mut self, store: &str, key: &str, value: &T) -> IdbResult<()> {
            let json = serde_json::to_string(value)
                .map_err(|e| format!("Failed to serialize the value of `{key}` for `{store}`: {e}"))?;
            self.put(store, key, &json)
        }

        /// Queue the removal of `key`.
        pub fn delete(&mut self, store: &str, key: &str) -> IdbResult<()> {
            self.transaction
                .object_store(store)
                .map_err(|e| format!("Failed to reach the store `{store}`: {e:?}"))?
                .delete(&JsValue::from_str(key))
                .map_err(|e| format!("Failed to delete `{key}` from `{store}`: {e:?}"))?;
            Ok(())
        }

        /// Queue the removal of everything in `store`.
        pub fn clear(&mut self, store: &str) -> IdbResult<()> {
            self.transaction
                .object_store(store)
                .map_err(|e| format!("Failed to reach the store `{store}`: {e:?}"))?
                .clear()
                .map_err(|e| format!("Failed to clear `{store}`: {e:?}"))?;
            Ok(())
        }

        /// Commit: everything queued happens, or the error says why none did.
        pub async fn commit(self, stores: &str) -> IdbResult<()> {
            self.transaction
                .await
                .into_result()
                .map_err(|e| format!("The transaction on {stores} failed: {e:?}"))
        }
    }
}

#[cfg(not(feature = "web"))]
mod native {
    use super::IdbResult;

    const UNSUPPORTED: &str = "IndexedDB is only available on the web build";

    /// Nothing, off the web: every call says so.
    #[derive(Debug)]
    pub struct IdbKvDb;

    impl IdbKvDb {
        pub async fn open(
            _name: &str,
            _version: u32,
            _stores: &[&str],
            _obsolete: &[&str],
        ) -> IdbResult<Self> {
            failed()
        }
        pub fn writing(&self, _stores: &[&str]) -> IdbResult<Writing<'_>> {
            failed()
        }
        // Off the web the JSON helpers answer for themselves, so the two
        // primitives they are built on go uncalled.
        pub async fn get(&self, _store: &str, _key: &str) -> IdbResult<Option<String>> {
            failed()
        }
        pub async fn get_many(
            &self,
            _store: &str,
            _keys: &[String],
        ) -> IdbResult<Vec<(String, Option<String>)>> {
            failed()
        }
        pub async fn get_json<T: serde::de::DeserializeOwned>(
            &self,
            _store: &str,
            _key: &str,
        ) -> IdbResult<Option<T>> {
            failed()
        }
        pub async fn put(&self, _store: &str, _key: &str, _value: &str) -> IdbResult<()> {
            failed()
        }
        pub async fn put_json<T: serde::Serialize + ?Sized>(
            &self,
            _store: &str,
            _key: &str,
            _value: &T,
        ) -> IdbResult<()> {
            failed()
        }
        pub async fn put_many(&self, _store: &str, _entries: &[(&str, &str)]) -> IdbResult<()> {
            failed()
        }
        pub async fn put_many_json<T: serde::Serialize>(
            &self,
            _store: &str,
            _entries: &[(&str, &T)],
        ) -> IdbResult<()> {
            failed()
        }
        pub async fn delete(&self, _store: &str, _key: &str) -> IdbResult<()> {
            failed()
        }
        pub async fn count(&self, _store: &str) -> IdbResult<u32> {
            failed()
        }
        pub async fn get_all_keys(&self, _store: &str) -> IdbResult<Vec<String>> {
            failed()
        }
        pub async fn get_all(&self, _store: &str) -> IdbResult<Vec<(String, String)>> {
            failed()
        }
        pub async fn get_all_json<T: serde::de::DeserializeOwned>(&self, _store: &str) -> IdbResult<Vec<T>> {
            failed()
        }
        pub async fn delete_all(&self, _stores: &[&str]) -> IdbResult<()> {
            failed()
        }
    }

    /// Nothing, off the web.
    pub struct Writing<'a> {
        _not_open: std::marker::PhantomData<&'a ()>,
    }

    impl Writing<'_> {
        pub fn put(&mut self, _store: &str, _key: &str, _value: &str) -> IdbResult<()> {
            failed()
        }
        pub fn put_json<T: serde::Serialize + ?Sized>(
            &mut self,
            _store: &str,
            _key: &str,
            _value: &T,
        ) -> IdbResult<()> {
            failed()
        }
        pub fn delete(&mut self, _store: &str, _key: &str) -> IdbResult<()> {
            failed()
        }
        pub fn clear(&mut self, _store: &str) -> IdbResult<()> {
            failed()
        }
        pub async fn commit(self, _stores: &str) -> IdbResult<()> {
            failed()
        }
    }

    fn failed<T>() -> IdbResult<T> {
        Err(UNSUPPORTED.to_string())
    }
}
