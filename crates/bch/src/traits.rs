//! Platform-agnostic async traits for Fulcrum JSON-RPC transport, encrypted persistence,
//! and wall-clock timestamps.

use async_trait::async_trait;
use serde_json::Value;

use crate::error::BchResult;
use crate::fulcrum::FulcrumHandshake;

/// One Electrum Cash JSON-RPC 2.0 request item for batched Fulcrum calls.
#[derive(Debug, Clone)]
pub struct BchRpcRequest {
    pub method: String,
    pub params: Vec<Value>,
}

impl BchRpcRequest {
    pub fn new(method: impl Into<String>, params: Vec<Value>) -> Self {
        Self {
            method: method.into(),
            params,
        }
    }
}

/// Platform Fulcrum WebSocket / JSON-RPC transport.
#[async_trait(?Send)]
pub trait BchFulcrumTransport {
    /// Execute a single Electrum Cash JSON-RPC call.
    async fn call(&self, method: &str, params: Vec<Value>) -> BchResult<Value>;

    /// Execute a batch of Electrum Cash JSON-RPC calls preserving order.
    async fn batch(&self, requests: Vec<BchRpcRequest>) -> BchResult<Vec<BchResult<Value>>> {
        let mut results = Vec::with_capacity(requests.len());
        for req in requests {
            results.push(self.call(&req.method, req.params).await);
        }
        Ok(results)
    }

    /// Negotiated Electrum protocol `(major, minor)` version (e.g. `(1, 5)` for CashTokens `token_data`).
    fn server_protocol_version(&self) -> (u32, u32) {
        self.handshake_info()
            .map(|hs| hs.protocol_version)
            .unwrap_or((1, 4))
    }

    /// Return cached verified handshake metadata for this persistent connection, if already completed.
    /// Prevents sending duplicate `server.version` RPCs (which real Fulcrum servers reject).
    fn handshake_info(&self) -> Option<FulcrumHandshake> {
        None
    }

    /// Store verified handshake metadata on this persistent connection.
    fn set_handshake_info(&self, _handshake: FulcrumHandshake) {}

    /// Advance the cached tip height on this connection when a live header push arrives.
    fn update_tip_height(&self, _tip_height: u64) {}

    /// Connected server URL for diagnostics/state recording.
    fn server_url(&self) -> &str;
}

/// Encrypted key-value persistence backend (IndexedDB on Web, atomic `.enc` file on Native).
#[async_trait(?Send)]
pub trait BchStorage {
    async fn load_blob(&self, key: &str) -> BchResult<Option<Vec<u8>>>;
    async fn save_blob(&self, key: &str, data: &[u8]) -> BchResult<()>;
    async fn delete_blob(&self, key: &str) -> BchResult<()>;
}

/// Wall-clock Unix timestamp provider (backed by `platform::timestamp::now_secs()`).
pub trait BchClock {
    fn now_secs(&self) -> u64;
}
