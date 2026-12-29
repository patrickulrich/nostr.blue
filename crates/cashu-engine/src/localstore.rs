//! Platform-abstracted Cashu `WalletDatabase` handle (`IndexedDbDatabase` on
//! Web WASM Worker, `cdk_redb::WalletRedbDatabase` on native Desktop / Android).

use std::sync::Arc;

use cdk_common::database::{self as cdk_database, WalletDatabase};

#[cfg(feature = "native")]
const NATIVE_EXTRAS_PRIMARY_NS: &str = "nostr_blue";
#[cfg(feature = "native")]
const NATIVE_EXTRAS_SECONDARY_NS: &str = "wallet_extras";
#[cfg(feature = "native")]
const LEGACY_REDB_NAME: &str = "wallet.redb";
#[cfg(feature = "native")]
const LEGACY_REDB_ASIDE_NAME: &str = "wallet_legacy.redb";
#[cfg(feature = "native")]
const LEGACY_REDB_CLAIMED_NAME: &str = "wallet_legacy.claimed";

#[derive(Clone)]
pub struct EngineLocalstore {
    erased: Arc<dyn WalletDatabase<cdk_database::Error> + Send + Sync>,
    #[cfg(not(feature = "native"))]
    concrete: Arc<crate::idb::IndexedDbDatabase>,
    #[cfg(feature = "native")]
    concrete: Arc<cdk_redb::WalletRedbDatabase>,
    #[cfg(feature = "native")]
    pending_events_lock: Arc<tokio::sync::Mutex<()>>,
}

impl std::fmt::Debug for EngineLocalstore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineLocalstore")
            .field("backend", &self.erased)
            .finish()
    }
}

impl EngineLocalstore {
    pub fn erased(&self) -> Arc<dyn WalletDatabase<cdk_database::Error> + Send + Sync> {
        self.erased.clone()
    }

    pub fn close(&self) {
        #[cfg(not(feature = "native"))]
        self.concrete.close();
    }

    pub async fn open(
        account_pubkey_hex: Option<&str>,
        seed_tag: Option<&str>,
        data_dir: Option<&str>,
        legacy_claimed_on_host: bool,
        legacy_per_account_claimed_on_host: bool,
    ) -> Result<(Self, Option<String>), String> {
        #[cfg(not(feature = "native"))]
        {
            let _ = data_dir;
            let (store, claim_stamp) = crate::idb::IndexedDbDatabase::new_for_account(
                account_pubkey_hex,
                seed_tag,
                legacy_claimed_on_host,
                legacy_per_account_claimed_on_host,
            )
            .await
            .map_err(|e| format!("Failed to open Cashu IndexedDB: {e}"))?;
            let arc = Arc::new(store);
            Ok((
                Self {
                    erased: arc.clone(),
                    concrete: arc,
                },
                claim_stamp,
            ))
        }

        #[cfg(feature = "native")]
        {
            let _ = (legacy_claimed_on_host, legacy_per_account_claimed_on_host);
            let dir = data_dir
                .map(std::path::PathBuf::from)
                .ok_or_else(|| "Native Cashu Init requires data_dir".to_string())?;
            let path = account_redb_path(&dir, account_pubkey_hex, seed_tag);
            let should_migrate_legacy = seed_tag.is_none();
            let store = tokio::task::spawn_blocking(
                move || -> Result<cdk_redb::WalletRedbDatabase, String> {
                    if should_migrate_legacy {
                        migrate_legacy_redb(&dir, &path);
                    }
                    if let Some(parent) = path.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| {
                            format!("Failed to create wallet data dir {}: {e}", parent.display())
                        })?;
                    }
                    let v6_sentinel = path.with_extension("redb.v6.ok");
                    if path.exists() && !v6_sentinel.exists() {
                        let bak = path.with_extension("redb.v5.bak");
                        if !bak.exists() {
                            match std::fs::copy(&path, &bak) {
                                Ok(_) => log::info!(
                                    "Created pre-migration backup of wallet database at {}",
                                    bak.display()
                                ),
                                Err(e) => log::warn!(
                                    "Failed to back up wallet database {} to {}: {e}",
                                    path.display(),
                                    bak.display()
                                ),
                            }
                        }
                    }
                    let db = cdk_redb::WalletRedbDatabase::new(&path).map_err(|e| {
                        format!(
                            "Failed to create wallet database at {}: {e}",
                            path.display()
                        )
                    })?;
                    if !v6_sentinel.exists() {
                        let _ = std::fs::write(&v6_sentinel, b"6");
                    }
                    log::info!("Opened cdk-redb wallet localstore at {}", path.display());
                    Ok(db)
                },
            )
            .await
            .map_err(|e| format!("Wallet localstore open task failed: {e}"))??;
            // CDK 0.18.8 workaround: `WalletRedbDatabase::new` omits `SAGAS_TABLE`
            // on fresh v6 databases, causing `get_incomplete_sagas()` and saga
            // recovery to fail with `TableDoesNotExist` until a write transaction
            // creates the table. Materialize it eagerly with a benign nil delete.
            ensure_redb_sagas_table(&store).await?;
            let arc = Arc::new(store);
            Ok((
                Self {
                    erased: arc.clone(),
                    concrete: arc,
                    pending_events_lock: Arc::new(tokio::sync::Mutex::new(())),
                },
                None,
            ))
        }
    }

    pub async fn load_extra_json(&self, slot: &str) -> Result<Option<String>, String> {
        #[cfg(not(feature = "native"))]
        {
            self.concrete
                .load_extra_json(slot)
                .await
                .map_err(|e| format!("Failed loading localstore extra '{slot}': {e}"))
        }
        #[cfg(feature = "native")]
        {
            let _guard = if slot == "pending_events" {
                Some(self.pending_events_lock.lock().await)
            } else {
                None
            };
            let Some(bytes) = self
                .concrete
                .kv_read(NATIVE_EXTRAS_PRIMARY_NS, NATIVE_EXTRAS_SECONDARY_NS, slot)
                .await
                .map_err(|e| format!("Failed reading native extra '{slot}': {e}"))?
            else {
                return Ok(None);
            };
            let json = String::from_utf8(bytes)
                .map_err(|e| format!("Invalid UTF-8 in native extra '{slot}': {e}"))?;
            Ok(Some(json))
        }
    }

    pub async fn save_extra_json(&self, slot: &str, json: &str) -> Result<(), String> {
        #[cfg(not(feature = "native"))]
        {
            self.concrete
                .save_extra_json(slot, json)
                .await
                .map_err(|e| format!("Failed saving localstore extra '{slot}': {e}"))
        }
        #[cfg(feature = "native")]
        {
            let _guard = if slot == "pending_events" {
                Some(self.pending_events_lock.lock().await)
            } else {
                None
            };
            self.concrete
                .kv_write(
                    NATIVE_EXTRAS_PRIMARY_NS,
                    NATIVE_EXTRAS_SECONDARY_NS,
                    slot,
                    json.as_bytes(),
                )
                .await
                .map_err(|e| format!("Failed writing native extra '{slot}': {e}"))
        }
    }

    pub async fn remove_pending_event(&self, event_id: &str) -> Result<(), String> {
        #[cfg(not(feature = "native"))]
        {
            self.concrete
                .remove_pending_event(event_id)
                .await
                .map_err(|e| format!("Failed removing pending event '{event_id}': {e}"))
        }
        #[cfg(feature = "native")]
        {
            let _guard = self.pending_events_lock.lock().await;
            let Some(bytes) = self
                .concrete
                .kv_read(
                    NATIVE_EXTRAS_PRIMARY_NS,
                    NATIVE_EXTRAS_SECONDARY_NS,
                    "pending_events",
                )
                .await
                .map_err(|e| format!("Failed reading pending_events: {e}"))?
            else {
                return Ok(());
            };
            let mut events: Vec<serde_json::Value> = serde_json::from_slice(&bytes)
                .map_err(|e| format!("Failed parsing pending_events JSON: {e}"))?;
            let prev = events.len();
            events.retain(|e| e.get("id").and_then(|v| v.as_str()) != Some(event_id));
            if events.len() != prev {
                let updated = serde_json::to_vec(&events)
                    .map_err(|e| format!("Failed serializing pending_events: {e}"))?;
                self.concrete
                    .kv_write(
                        NATIVE_EXTRAS_PRIMARY_NS,
                        NATIVE_EXTRAS_SECONDARY_NS,
                        "pending_events",
                        &updated,
                    )
                    .await
                    .map_err(|e| format!("Failed saving pending_events: {e}"))?;
            }
            Ok(())
        }
    }
}

#[cfg(feature = "native")]
fn account_redb_path(
    data_dir: &std::path::Path,
    pubkey_hex: Option<&str>,
    seed_tag: Option<&str>,
) -> std::path::PathBuf {
    match pubkey_hex.map(|hex| hex.get(..16).filter(|prefix| prefix.len() == 16)) {
        Some(Some(prefix)) => match seed_tag
            .filter(|t| t.len() == 8 && t.chars().all(|c| c.is_ascii_hexdigit()))
        {
            Some(tag) => data_dir.join(format!("wallet_{prefix}_{tag}.redb")),
            None => data_dir.join(format!("wallet_{prefix}.redb")),
        },
        _ => data_dir.join(LEGACY_REDB_NAME),
    }
}

#[cfg(feature = "native")]
fn migrate_legacy_redb(data_dir: &std::path::Path, account_path: &std::path::Path) {
    let legacy = data_dir.join(LEGACY_REDB_NAME);
    let aside = data_dir.join(LEGACY_REDB_ASIDE_NAME);
    let claimed = data_dir.join(LEGACY_REDB_CLAIMED_NAME);
    if legacy.exists() && !aside.exists() {
        if let Err(e) = std::fs::rename(&legacy, &aside) {
            log::warn!(
                "Could not set the legacy wallet database aside ({} -> {}): {e}",
                legacy.display(),
                aside.display()
            );
            return;
        }
        log::info!(
            "Legacy shared wallet database set aside at {}",
            aside.display()
        );
    }
    if aside.exists() && !claimed.exists() && !account_path.exists() && account_path != aside {
        if let Some(parent) = account_path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            log::warn!("Could not create wallet data dir {}: {e}", parent.display());
            return;
        }
        match std::fs::copy(&aside, account_path) {
            Ok(_) => {
                if let Err(e) =
                    std::fs::write(&claimed, account_path.to_string_lossy().as_bytes())
                {
                    log::warn!(
                        "Could not write legacy claim sentinel {}: {e}",
                        claimed.display()
                    );
                }
                log::info!(
                    "Claimed the legacy wallet database for this account at {}",
                    account_path.display()
                );
            }
            Err(e) => log::warn!(
                "Could not copy the legacy wallet database to {}: {e}",
                account_path.display()
            ),
        }
    }
}

#[cfg(feature = "native")]
async fn ensure_redb_sagas_table(db: &cdk_redb::WalletRedbDatabase) -> Result<(), String> {
    db.delete_saga(&uuid::Uuid::nil())
        .await
        .map_err(|e| format!("Failed to initialize wallet sagas table: {e}"))
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fresh_native_localstore_initializes_sagas_table_for_recovery() {
        let dir = std::env::temp_dir().join(format!(
            "nostrblue-sagas-init-test-{}",
            uuid::Uuid::new_v4()
        ));
        let dir_str = dir.to_string_lossy().into_owned();
        let pk = "ab".repeat(32);

        let (ls, stamp) =
            EngineLocalstore::open(Some(&pk), Some("deadbeef"), Some(&dir_str), false, false)
                .await
                .expect("open fresh native localstore");
        assert!(stamp.is_none());

        let sagas = ls
            .erased()
            .get_incomplete_sagas()
            .await
            .expect("get_incomplete_sagas must succeed on a fresh DB without TableDoesNotExist");
        assert!(sagas.is_empty());

        let missing = ls
            .erased()
            .get_saga(&uuid::Uuid::new_v4())
            .await
            .expect("get_saga must succeed on a fresh DB");
        assert!(missing.is_none());

        drop(ls);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
