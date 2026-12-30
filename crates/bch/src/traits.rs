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

    /// Synchronize active 0-conf Double-Spend Proof (`blockchain.transaction.dsproof.subscribe` /
    /// `unsubscribe`) push subscriptions for the wallet's currently unconfirmed transactions.
    ///
    /// Default no-op for unit-test / mock transports; live Fulcrum WebSocket transports override
    /// this to subscribe newly added unconfirmed txids and unsubscribe confirmed/dropped ones.
    fn sync_dsproof_subscriptions(&self, _txids: Vec<String>) {}

    /// Independently cross-check a mainnet block header at `height` against a second distinct
    /// curated Fulcrum server when SPV verification is required.
    ///
    /// Default implementation returns `Ok(true)` for unit-test / mock transports; production
    /// curated-pool transports override this to corroborate `expected_block_hash` against a
    /// distinct server and fail closed on disagreement or reachability failure.
    async fn cross_check_block_header(
        &self,
        _height: u64,
        _expected_block_hash: &str,
    ) -> BchResult<bool> {
        Ok(true)
    }

    /// Independently cross-check a candidate SPV sync checkpoint `(cp_height, block_hash,
    /// header_merkle_root)` across `>= 2` distinct curated Fulcrum servers (`>= 3` total
    /// independent servers including the primary connection).
    ///
    /// Custom / Tor single-server transports and unit-test mocks return `Ok(false)` (never
    /// leaking to clearnet servers), causing `BchHeaderChain` to fall back cleanly to the
    /// hardcoded block `792,772` anchor.
    async fn cross_check_checkpoint(
        &self,
        _cp_height: u64,
        _expected_block_hash: &str,
        _expected_merkle_root: &str,
    ) -> BchResult<bool> {
        Ok(false)
    }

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

/// Unencrypted binary key-value storage for public Bitcoin Cash SPV header chunks.
///
/// Kept strictly separate from [`BchStorage`] (encrypted `NBB1` wallet state) so public
/// block headers persist as compact raw bytes (`Uint8Array` in IndexedDB v2 `"headers"` on
/// Web, atomic `.tmp` -> `.bin` files on Native), are shared across accounts, and are never
/// re-encrypted on wallet writes or deleted by account vault purges.
#[async_trait(?Send)]
pub trait BchHeaderStorage {
    async fn load_bytes(&self, key: &str) -> BchResult<Option<Vec<u8>>>;
    async fn save_bytes(&self, key: &str, data: &[u8]) -> BchResult<()>;
    async fn delete_bytes(&self, key: &str) -> BchResult<()>;
    async fn clear_prefix(&self, prefix: &str) -> BchResult<()>;
}

/// Wall-clock Unix timestamp provider (backed by `platform::timestamp::now_secs()`).
pub trait BchClock {
    fn now_secs(&self) -> u64;
}
