#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

//! The AI stores' database on the web: the provider state and the chat
//! history, each under its own object store, in one IndexedDB.

use crate::platform::indexeddb::IdbKvDb;

pub const DB_NAME: &str = "nostr_blue_ai_providers";
pub const DB_VERSION: u32 = 2;
pub const STORE_SETTINGS: &str = "settings";
pub const STORE_CHAT_HISTORY: &str = "chat_history";

/// Open the database, creating its stores where they are missing.
pub async fn open(context: &str) -> Result<IdbKvDb, String> {
    IdbKvDb::open(DB_NAME, DB_VERSION, &[STORE_SETTINGS, STORE_CHAT_HISTORY], &[])
        .await
        .map_err(|e| format!("Failed to open {context} database: {e}"))
}
