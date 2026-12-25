//! Cache a dataset and its server cursor under one key per provider.
use serde::{Serialize, de::DeserializeOwned};

#[cfg(not(feature = "native"))]
async fn db() -> Result<crate::platform::indexeddb::IdbKvDb, String> {
    crate::platform::indexeddb::IdbKvDb::open("nostr_blue_btcmap", 1, &["datasets"], &[]).await
}
#[cfg(feature = "native")]
fn db() -> Result<rusqlite::Connection, String> {
    let path = crate::platform::storage::data_dir().join("nostr-blue");
    std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    let db = rusqlite::Connection::open(path.join("btcmap.sqlite")).map_err(|e| e.to_string())?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS datasets (source TEXT PRIMARY KEY, payload BLOB NOT NULL)",
    )
    .map_err(|e| e.to_string())?;
    Ok(db)
}
pub async fn read<T: DeserializeOwned + Send + 'static>(key: String) -> Option<T> {
    #[cfg(not(feature = "native"))]
    {
        db().await
            .ok()?
            .get_json("datasets", &key)
            .await
            .ok()
            .flatten()
    }
    #[cfg(feature = "native")]
    {
        tokio::task::spawn_blocking(move || {
            let payload: Vec<u8> = db()
                .ok()?
                .query_row("SELECT payload FROM datasets WHERE source=?1", [key], |r| {
                    r.get(0)
                })
                .ok()?;
            serde_json::from_slice(&payload).ok()
        })
        .await
        .ok()
        .flatten()
    }
}
pub async fn write<T: Serialize + Send + Sync + 'static>(
    key: String,
    data: std::sync::Arc<T>,
) -> Result<(), String> {
    #[cfg(not(feature = "native"))]
    {
        db().await?.put_json("datasets", &key, data.as_ref()).await
    }
    #[cfg(feature = "native")]
    {
        tokio::task::spawn_blocking(move || {
            let payload = serde_json::to_vec(data.as_ref()).map_err(|e| e.to_string())?;
            db()?
                .execute(
                    "INSERT OR REPLACE INTO datasets VALUES (?1,?2)",
                    rusqlite::params![key, payload],
                )
                .map_err(|e| e.to_string())?;
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())?
    }
}
