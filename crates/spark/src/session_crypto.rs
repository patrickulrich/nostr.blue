//! XChaCha20-Poly1305 AEAD encrypted [`breez_sdk_spark::SessionStore`] decorator.
//!
//! Caches Spark operator & SSP auth tokens encrypted at rest under `NBS2`
//! (backward-compatible with `NBS1`) using the wallet's BIP-39 master seed,
//! persisted via [`SparkBlobStore`].

use std::collections::BTreeMap;
use std::sync::Arc;

use breez_sdk_spark::{PublicKey, Session, SessionStore, SessionStoreError};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::crypto_envelope::{open_json, seal_json};
use crate::error::SparkResult;
use crate::storage::SparkBlobStore;

const SESSION_STORE_DOMAIN_TAG: &str = "spark_session_store_v1";

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
struct StoredSession {
    token: String,
    #[zeroize(skip)]
    expiration: u64,
    refresh_token: Option<String>,
    #[zeroize(skip)]
    refresh_token_expiration: Option<u64>,
}

impl From<Session> for StoredSession {
    fn from(s: Session) -> Self {
        Self {
            token: s.token,
            expiration: s.expiration,
            refresh_token: s.refresh_token,
            refresh_token_expiration: s.refresh_token_expiration,
        }
    }
}

impl From<StoredSession> for Session {
    fn from(mut s: StoredSession) -> Self {
        Self {
            token: std::mem::take(&mut s.token),
            expiration: s.expiration,
            refresh_token: s.refresh_token.take(),
            refresh_token_expiration: s.refresh_token_expiration,
        }
    }
}

/// Encrypted `SessionStore` holding per-service sealed session blobs.
pub struct EncryptedSessionStore<P: SparkBlobStore> {
    master_seed: Zeroizing<[u8; 64]>,
    storage_key: String,
    backend: Arc<P>,
    /// Keyed by compressed service pubkey hex -> `NBS2` sealed `StoredSession`.
    sessions: RwLock<BTreeMap<String, Vec<u8>>>,
    flush_lock: Mutex<()>,
}

impl<P: SparkBlobStore> EncryptedSessionStore<P> {
    pub async fn open(
        master_seed: Zeroizing<[u8; 64]>,
        storage_key: String,
        backend: Arc<P>,
    ) -> SparkResult<Self> {
        let sessions = match backend.load_blob(&storage_key).await? {
            Some(blob) if !blob.is_empty() => {
                // Corrupt or stale session cache is non-fatal (SDK simply re-authenticates).
                open_json::<BTreeMap<String, Vec<u8>>>(
                    &master_seed,
                    SESSION_STORE_DOMAIN_TAG,
                    &blob,
                )
                .unwrap_or_default()
            }
            _ => BTreeMap::new(),
        };
        Ok(Self {
            master_seed,
            storage_key,
            backend,
            sessions: RwLock::new(sessions),
            flush_lock: Mutex::new(()),
        })
    }
}

#[cfg_attr(
    not(all(target_family = "wasm", target_os = "unknown")),
    async_trait::async_trait
)]
#[cfg_attr(
    all(target_family = "wasm", target_os = "unknown"),
    async_trait::async_trait(?Send)
)]
impl<P: SparkBlobStore + 'static> SessionStore for EncryptedSessionStore<P> {
    async fn get_session(
        &self,
        service_identity_key: PublicKey,
    ) -> Result<Session, SessionStoreError> {
        let key_hex = service_identity_key.to_string();
        let sealed = {
            let map = self.sessions.read().await;
            map.get(&key_hex).cloned()
        };
        let Some(blob) = sealed else {
            return Err(SessionStoreError::NotFound);
        };
        let entry_domain = format!("{SESSION_STORE_DOMAIN_TAG}:{key_hex}");
        let stored: StoredSession = open_json(&self.master_seed, &entry_domain, &blob)
            .map_err(|_| SessionStoreError::NotFound)?;
        Ok(stored.into())
    }

    async fn set_session(
        &self,
        service_identity_key: PublicKey,
        session: Session,
    ) -> Result<(), SessionStoreError> {
        let key_hex = service_identity_key.to_string();
        let entry_domain = format!("{SESSION_STORE_DOMAIN_TAG}:{key_hex}");
        let stored = StoredSession::from(session);
        let sealed = seal_json(&self.master_seed, &entry_domain, &stored)
            .map_err(|e| SessionStoreError::Generic(e.to_string()))?;
        drop(stored);

        // Stage against a cloned map and commit only after `save_blob` succeeds.
        let _guard = self.flush_lock.lock().await;
        let mut staged = self.sessions.read().await.clone();
        staged.insert(key_hex, sealed);
        let sealed_map = seal_json(&self.master_seed, SESSION_STORE_DOMAIN_TAG, &staged)
            .map_err(|e| SessionStoreError::Generic(e.to_string()))?;
        self.backend
            .save_blob(&self.storage_key, &sealed_map)
            .await
            .map_err(|e| SessionStoreError::Generic(e.to_string()))?;
        *self.sessions.write().await = staged;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;
    use crate::storage::InMemorySparkBlobStore;

    #[tokio::test]
    async fn encrypts_and_roundtrips_sessions_at_rest() {
        let backend = Arc::new(InMemorySparkBlobStore::new());
        let seed = Zeroizing::new([0x55u8; 64]);
        let pk = PublicKey::from_str(
            "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
        )
        .unwrap();

        let store = EncryptedSessionStore::open(seed.clone(), "sess_1".into(), backend.clone())
            .await
            .unwrap();
        assert!(matches!(
            store.get_session(pk).await,
            Err(SessionStoreError::NotFound)
        ));

        store
            .set_session(
                pk,
                Session {
                    token: "secret-operator-jwt-token".into(),
                    expiration: 1_900_000_000,
                    refresh_token: Some("secret-refresh".into()),
                    refresh_token_expiration: Some(1_900_086_400),
                },
            )
            .await
            .unwrap();

        let raw = backend.raw_blob("sess_1").expect("session blob saved");
        assert!(!String::from_utf8_lossy(&raw).contains("secret-operator-jwt-token"));

        let reloaded = EncryptedSessionStore::open(seed, "sess_1".into(), backend)
            .await
            .unwrap();
        let loaded = reloaded.get_session(pk).await.unwrap();
        assert_eq!(loaded.token, "secret-operator-jwt-token");
        assert_eq!(loaded.refresh_token.as_deref(), Some("secret-refresh"));
    }
}
