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
pub use web::IdbKvDb;

#[cfg(not(feature = "web"))]
pub use native::IdbKvDb;

/// The stores that are not read or written yet are the ones the remaining
/// IndexedDB users move onto as they adopt this; the allow goes with them.
#[cfg(feature = "web")]
#[allow(dead_code, reason = "each store method is used once its IndexedDB users have moved onto it")]
mod web {
    use super::IdbResult;
    use indexed_db_futures::prelude::*;
    use wasm_bindgen::JsValue;
    use web_sys::IdbTransactionMode;

    /// A key–value database in IndexedDB.
    pub struct IdbKvDb {
        db: IdbDatabase,
        stores: Vec<String>,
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
            let wanted: Vec<String> = stores.iter().map(|store| store.to_string()).collect();
            let created = wanted.clone();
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
            Ok(Self { db, stores: wanted })
        }

        /// Its stores.
        pub fn stores(&self) -> &[String] {
            &self.stores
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

        /// The value under `key`, as it was put there.
        pub async fn get(&self, store: &str, key: &str) -> IdbResult<Option<String>> {
            let what = format!("Failed to read `{key}` from `{store}`");
            let transaction = self.transaction(store, IdbTransactionMode::Readonly)?;
            let request = transaction
                .object_store(store)
                .map_err(|e| format!("{what}: {e:?}"))?
                .get(&JsValue::from_str(key))
                .map_err(|e| format!("{what}: {e:?}"))?;
            let value: Option<JsValue> = request.await.map_err(|e| format!("{what}: {e:?}"))?;
            Self::finish(transaction, store).await?;
            Ok(value.and_then(|value| value.as_string()))
        }

        /// The document under `key`, as it was put there by [`Self::put_json`].
        pub async fn get_json<T: serde::de::DeserializeOwned>(
            &self,
            store: &str,
            key: &str,
        ) -> IdbResult<Option<T>> {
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
            let transaction = self.transaction(store, IdbTransactionMode::Readwrite)?;
            transaction
                .object_store(store)
                .map_err(|e| format!("Failed to reach the store `{store}`: {e:?}"))?
                .put_key_val(&JsValue::from_str(key), &JsValue::from_str(value))
                .map_err(|e| format!("Failed to write `{key}` to `{store}`: {e:?}"))?;
            Self::finish(transaction, store).await
        }

        /// Put `value` under `key` as JSON, replacing what was there.
        pub async fn put_json<T: serde::Serialize + ?Sized>(
            &self,
            store: &str,
            key: &str,
            value: &T,
        ) -> IdbResult<()> {
            let json = serde_json::to_string(value)
                .map_err(|e| format!("Failed to serialize the value of `{key}` for `{store}`: {e}"))?;
            self.put(store, key, &json).await
        }

        /// Remove `key`; nothing happens when it is not there.
        pub async fn delete(&self, store: &str, key: &str) -> IdbResult<()> {
            let transaction = self.transaction(store, IdbTransactionMode::Readwrite)?;
            transaction
                .object_store(store)
                .map_err(|e| format!("Failed to reach the store `{store}`: {e:?}"))?
                .delete(&JsValue::from_str(key))
                .map_err(|e| format!("Failed to delete `{key}` from `{store}`: {e:?}"))?;
            Self::finish(transaction, store).await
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

        /// Remove everything in `stores`.
        pub async fn delete_all(&self, stores: &[&str]) -> IdbResult<()> {
            let names: Vec<&str> = stores.to_vec();
            let what = format!("Failed to clear {}", names.join(", "));
            let transaction = self
                .db
                .transaction_on_multi_with_mode(&names, IdbTransactionMode::Readwrite)
                .map_err(|e| format!("{what}: {e:?}"))?;
            for name in &names {
                transaction
                    .object_store(name)
                    .map_err(|e| format!("{what}: {e:?}"))?
                    .clear()
                    .map_err(|e| format!("{what}: {e:?}"))?;
            }
            transaction
                .await
                .into_result()
                .map_err(|e| format!("{what}: {e:?}"))
        }
    }
}

#[cfg(not(feature = "web"))]
#[allow(dead_code, reason = "the web build's surface, kept whole so a caller compiles on both")]
mod native {
    use super::IdbResult;

    const UNSUPPORTED: &str = "IndexedDB is only available on the web build";

    /// Nothing, off the web: every call says so.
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
        pub fn stores(&self) -> &[String] {
            &[]
        }
        pub async fn get(&self, _store: &str, _key: &str) -> IdbResult<Option<String>> {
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
        pub async fn delete(&self, _store: &str, _key: &str) -> IdbResult<()> {
            failed()
        }
        pub async fn get_all_keys(&self, _store: &str) -> IdbResult<Vec<String>> {
            failed()
        }
        pub async fn get_all(&self, _store: &str) -> IdbResult<Vec<(String, String)>> {
            failed()
        }
        pub async fn delete_all(&self, _stores: &[&str]) -> IdbResult<()> {
            failed()
        }
    }

    fn failed<T>() -> IdbResult<T> {
        Err(UNSUPPORTED.to_string())
    }
}
