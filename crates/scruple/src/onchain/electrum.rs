//! Batched HTTP JSON-RPC 2.0 `scruple-electrum` client over [`ScrupleTransport`].
//!
//! Works identically across Web WASM, Desktop, and FOSS Android with strict
//! `features.network` validation, response byte caps, UTXO row validation,
//! newest-first globally deduplicated address history, and 0-conf DSProof queries.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use scruple_cash_core::Network;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{ScrupleError, ScrupleResult};
use crate::onchain::coin_selection::SpendableUtxo;
use crate::onchain::tx::OutPoint;
use crate::traits::ScrupleTransport;
use crate::{L1_DUST_FLOOR_GRAINS, MIN_RELAY_FEE_PER_BYTE};

const DEFAULT_MAX_BATCH_SIZE: usize = 100;
const DEFAULT_MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const DEFAULT_MAX_FEE_RATE_PER_BYTE: u64 = 10_000;

/// Verified chain tip & policy parameters returned by `scruple-electrum`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainTipInfo {
    pub network: Network,
    pub height: u64,
    pub best_block_hash: Option<String>,
    pub mempool_count: Option<u64>,
    pub coinbase_maturity: u64,
    pub dust_floor: u64,
    pub min_relay_fee_per_byte: u64,
}

/// Deduplicated L1 transaction history entry across all wallet addresses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressHistoryEntry {
    pub txid: String,
    pub height: Option<u64>,
    pub timestamp: Option<u64>,
    pub net_delta_grains: i64,
    pub fee_grains: Option<u64>,
    pub confirmed: bool,
}

/// Active 0-conf double-spend fraud proof reported by `scruple-electrum`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoubleSpendProofSummary {
    pub outpoint: OutPoint,
    pub original_txid: String,
    pub conflicting_txid: Option<String>,
    pub raw_hex: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RpcErrorObj {
    code: i64,
    message: String,
}

#[derive(Debug, Deserialize)]
struct RpcResponse {
    id: Option<u64>,
    result: Option<Value>,
    error: Option<RpcErrorObj>,
}

#[derive(Debug, Deserialize)]
struct ElectrumFeaturesDto {
    network: String,
    #[serde(default = "default_maturity")]
    coinbase_maturity: u64,
    #[serde(default = "default_dust")]
    dust_floor: u64,
    #[serde(default = "default_min_fee")]
    min_relay_fee_per_byte: u64,
}

fn default_maturity() -> u64 {
    100
}
fn default_dust() -> u64 {
    L1_DUST_FLOOR_GRAINS
}
fn default_min_fee() -> u64 {
    MIN_RELAY_FEE_PER_BYTE
}

#[derive(Debug, Deserialize)]
struct HealthDto {
    height: Option<u64>,
    tip_hash: Option<String>,
    best_block_hash: Option<String>,
    mempool_txs: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct ListUnspentRowDto {
    tx_hash: String,
    height: u64,
    tx_index: u32,
    out_index: u32,
    value: u64,
    addr_version: u8,
    #[serde(default)]
    is_coinbase: bool,
    #[serde(default = "default_true")]
    mature: bool,
    #[serde(default)]
    spent_in_mempool: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct HistoryBatchDto {
    #[serde(default)]
    total: u64,
    #[serde(default)]
    items: Vec<HistoryItemDto>,
}

#[derive(Debug, Deserialize)]
struct HistoryItemDto {
    tx_hash: String,
    height: i64,
    timestamp: Option<u64>,
    fee: Option<u64>,
    net_delta: i64,
}

#[derive(Debug, Deserialize)]
struct DsProofDto {
    outpoint: Value,
    original_txid: String,
    conflicting_txid: Option<String>,
    raw_hex: Option<String>,
}

fn parse_network_strict(raw: &str) -> ScrupleResult<Network> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "mainnet" | "main" => Ok(Network::Mainnet),
        "testnet" | "test" => Ok(Network::Testnet),
        "devnet" | "regtest" | "dev" => Ok(Network::Devnet),
        other => Err(ScrupleError::InvalidResponse(format!(
            "unsupported scruple-electrum network '{other}'"
        ))),
    }
}

fn network_name(net: Network) -> &'static str {
    match net {
        Network::Mainnet => "mainnet",
        Network::Testnet => "testnet",
        Network::Devnet => "devnet",
    }
}

fn is_64_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_outpoint_value(v: &Value) -> ScrupleResult<OutPoint> {
    if let Some(s) = v.as_str() {
        let mut parts = s.split(':');
        let height: u64 = parts
            .next()
            .and_then(|p| p.parse().ok())
            .ok_or_else(|| ScrupleError::InvalidResponse(format!("invalid outpoint '{s}'")))?;
        let tx_index: u32 = parts
            .next()
            .and_then(|p| p.parse().ok())
            .ok_or_else(|| ScrupleError::InvalidResponse(format!("invalid outpoint '{s}'")))?;
        let out_index: u32 = parts
            .next()
            .and_then(|p| p.parse().ok())
            .ok_or_else(|| ScrupleError::InvalidResponse(format!("invalid outpoint '{s}'")))?;
        return Ok(OutPoint {
            height,
            tx_index,
            out_index,
        });
    }
    if let Some(obj) = v.as_object() {
        let height = obj
            .get("height")
            .and_then(Value::as_u64)
            .ok_or_else(|| ScrupleError::InvalidResponse("dsproof missing outpoint.height".into()))?;
        let tx_index = obj
            .get("tx_index")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| ScrupleError::InvalidResponse("dsproof missing outpoint.tx_index".into()))?;
        let out_index = obj
            .get("out_index")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| ScrupleError::InvalidResponse("dsproof missing outpoint.out_index".into()))?;
        return Ok(OutPoint {
            height,
            tx_index,
            out_index,
        });
    }
    Err(ScrupleError::InvalidResponse(
        "malformed dsproof outpoint".into(),
    ))
}

/// Stateless batched JSON-RPC 2.0 `scruple-electrum` HTTP client.
pub struct ElectrumClient<T: ScrupleTransport> {
    base_url: String,
    expected_network: Option<Network>,
    transport: Arc<T>,
    next_id: AtomicU64,
    max_batch_size: usize,
    max_response_bytes: usize,
    max_fee_rate_per_byte: u64,
}

impl<T: ScrupleTransport> ElectrumClient<T> {
    pub fn new(base_url: impl Into<String>, expected_network: Option<Network>, transport: Arc<T>) -> Self {
        let trimmed = base_url.into().trim().trim_end_matches('/').to_string();
        Self {
            base_url: trimmed,
            expected_network,
            transport,
            next_id: AtomicU64::new(1),
            max_batch_size: DEFAULT_MAX_BATCH_SIZE,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            max_fee_rate_per_byte: DEFAULT_MAX_FEE_RATE_PER_BYTE,
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    async fn post_rpc(&self, body: &str) -> ScrupleResult<Vec<u8>> {
        let url = format!("{}/", self.base_url);
        let resp = self.transport.post_json(&url, body).await?;
        if resp.body.len() > self.max_response_bytes {
            return Err(ScrupleError::InvalidResponse(format!(
                "electrum HTTP response {} bytes exceeds cap {}",
                resp.body.len(),
                self.max_response_bytes
            )));
        }
        if !(200..300).contains(&resp.status) {
            let preview = String::from_utf8_lossy(&resp.body);
            return Err(ScrupleError::Transport(format!(
                "electrum HTTP {}: {}",
                resp.status,
                preview.chars().take(200).collect::<String>()
            )));
        }
        Ok(resp.body)
    }

    /// Execute a single JSON-RPC 2.0 method call.
    pub async fn call<R: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        params: Value,
    ) -> ScrupleResult<R> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let raw = self.post_rpc(&req.to_string()).await?;
        let resp: RpcResponse = serde_json::from_slice(&raw)
            .map_err(|e| ScrupleError::InvalidResponse(format!("electrum JSON decode ({method}): {e}")))?;
        if let Some(err) = resp.error {
            return Err(ScrupleError::Electrum {
                method: method.to_string(),
                code: Some(err.code),
                message: err.message,
            });
        }
        let val = resp.result.unwrap_or(Value::Null);
        serde_json::from_value(val)
            .map_err(|e| ScrupleError::InvalidResponse(format!("electrum result ({method}): {e}")))
    }

    /// Execute a batched JSON-RPC 2.0 call, automatically chunked to `max_batch_size`.
    pub async fn batch<R: for<'de> Deserialize<'de>>(
        &self,
        calls: &[(String, Value)],
    ) -> ScrupleResult<Vec<R>> {
        if calls.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(calls.len());
        for chunk in calls.chunks(self.max_batch_size) {
            let mut ids = Vec::with_capacity(chunk.len());
            let mut payload = Vec::with_capacity(chunk.len());
            for (method, params) in chunk {
                let id = self.next_id.fetch_add(1, Ordering::Relaxed);
                ids.push((id, method.as_str()));
                payload.push(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": method,
                    "params": params,
                }));
            }
            let body = serde_json::to_string(&payload)
                .map_err(|e| ScrupleError::InvalidArgument(e.to_string()))?;
            let raw = self.post_rpc(&body).await?;
            let items: Vec<RpcResponse> = serde_json::from_slice(&raw).map_err(|e| {
                ScrupleError::InvalidResponse(format!("electrum batch JSON decode: {e}"))
            })?;
            let mut by_id: BTreeMap<u64, RpcResponse> = BTreeMap::new();
            for item in items {
                if let Some(id) = item.id {
                    by_id.insert(id, item);
                }
            }
            for (id, method) in ids {
                let item = by_id.remove(&id).ok_or_else(|| ScrupleError::Electrum {
                    method: method.to_string(),
                    code: None,
                    message: format!("missing batch response id {id}"),
                })?;
                if let Some(err) = item.error {
                    return Err(ScrupleError::Electrum {
                        method: method.to_string(),
                        code: Some(err.code),
                        message: err.message,
                    });
                }
                let val = item.result.unwrap_or(Value::Null);
                let parsed: R = serde_json::from_value(val).map_err(|e| {
                    ScrupleError::InvalidResponse(format!("electrum batch result ({method}): {e}"))
                })?;
                out.push(parsed);
            }
        }
        Ok(out)
    }

    /// Fetch verified chain tip info & validate `features.network` strictly.
    pub async fn get_chain_info(&self) -> ScrupleResult<ChainTipInfo> {
        let features: ElectrumFeaturesDto = self.call("server.features", json!([])).await?;
        let network = parse_network_strict(&features.network)?;
        if let Some(expected) = self.expected_network
            && network != expected
        {
            return Err(ScrupleError::NetworkMismatch {
                expected: network_name(expected).to_string(),
                actual: network_name(network).to_string(),
            });
        }

        let mut height = 0u64;
        let mut best_block_hash = None;
        let mut mempool_count = None;
        let health_url = format!("{}/health", self.base_url);
        if let Ok(resp) = self.transport.get(&health_url).await
            && (200..300).contains(&resp.status)
            && resp.body.len() <= 65_536
            && let Ok(h) = serde_json::from_slice::<HealthDto>(&resp.body)
        {
            if let Some(ht) = h.height {
                height = ht;
            }
            best_block_hash = h.tip_hash.or(h.best_block_hash);
            mempool_count = h.mempool_txs;
        }

        Ok(ChainTipInfo {
            network,
            height,
            best_block_hash,
            mempool_count,
            coinbase_maturity: features.coinbase_maturity,
            dust_floor: features.dust_floor.max(L1_DUST_FLOOR_GRAINS),
            min_relay_fee_per_byte: features
                .min_relay_fee_per_byte
                .max(MIN_RELAY_FEE_PER_BYTE),
        })
    }

    /// Fetch unspent outputs for `(addr_hash_hex, hd_index)` pairs in batched RPC calls.
    pub async fn get_utxos(
        &self,
        addrs: &[(String, u32)],
    ) -> ScrupleResult<Vec<SpendableUtxo>> {
        if addrs.is_empty() {
            return Ok(Vec::new());
        }
        let calls: Vec<(String, Value)> = addrs
            .iter()
            .map(|(h, _)| ("blockchain.address.listunspent".to_string(), json!([h])))
            .collect();
        let batches: Vec<Vec<ListUnspentRowDto>> = self.batch(&calls).await?;
        let mut utxos = Vec::new();
        for ((addr_hash_hex, hd_index), rows) in addrs.iter().zip(batches) {
            let norm_hash = addr_hash_hex.to_ascii_lowercase();
            for row in rows {
                if !is_64_hex(&row.tx_hash)
                    || row.value == 0
                    || (row.addr_version != 1 && row.addr_version != 2)
                {
                    return Err(ScrupleError::Electrum {
                        method: "blockchain.address.listunspent".into(),
                        code: None,
                        message: format!("malformed UTXO row for {norm_hash}"),
                    });
                }
                utxos.push(SpendableUtxo {
                    outpoint: OutPoint {
                        height: row.height,
                        tx_index: row.tx_index,
                        out_index: row.out_index,
                    },
                    txid: row.tx_hash.to_ascii_lowercase(),
                    addr_version: row.addr_version,
                    addr_hash_hex: norm_hash.clone(),
                    hd_index: *hd_index,
                    amount_grains: row.value,
                    is_coinbase: row.is_coinbase,
                    mature: row.mature,
                    spent_in_mempool: row.spent_in_mempool,
                });
            }
        }
        Ok(utxos)
    }

    /// Return the subset of `addr_hashes` that have ever appeared in transaction history.
    pub async fn get_seen_addresses(&self, addr_hashes: &[String]) -> ScrupleResult<Vec<String>> {
        if addr_hashes.is_empty() {
            return Ok(Vec::new());
        }
        let calls: Vec<(String, Value)> = addr_hashes
            .iter()
            .map(|h| ("blockchain.address.get_history".to_string(), json!([h, 0, 1])))
            .collect();
        let batches: Vec<HistoryBatchDto> = self.batch(&calls).await?;
        let mut seen = Vec::new();
        for (hash, hist) in addr_hashes.iter().zip(batches) {
            if hist.total > 0 || !hist.items.is_empty() {
                seen.push(hash.to_ascii_lowercase());
            }
        }
        Ok(seen)
    }

    /// Fetch globally deduplicated, newest-first transaction history across `addr_hashes`.
    pub async fn get_address_history(
        &self,
        addr_hashes: &[String],
        limit: usize,
        offset: usize,
    ) -> ScrupleResult<Vec<AddressHistoryEntry>> {
        if addr_hashes.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let per_addr_limit = (offset.saturating_add(limit)).min(1_000);
        let calls: Vec<(String, Value)> = addr_hashes
            .iter()
            .map(|h| {
                (
                    "blockchain.address.get_history".to_string(),
                    json!([h, 0, per_addr_limit]),
                )
            })
            .collect();
        let batches: Vec<HistoryBatchDto> = self.batch(&calls).await?;

        let mut merged: BTreeMap<String, AddressHistoryEntry> = BTreeMap::new();
        for batch in batches {
            for item in batch.items {
                let txid = item.tx_hash.to_ascii_lowercase();
                let confirmed = item.height >= 0;
                if let Some(existing) = merged.get_mut(&txid) {
                    existing.net_delta_grains =
                        existing.net_delta_grains.saturating_add(item.net_delta);
                } else {
                    merged.insert(
                        txid.clone(),
                        AddressHistoryEntry {
                            txid,
                            height: if confirmed {
                                Some(item.height as u64)
                            } else {
                                None
                            },
                            timestamp: item.timestamp,
                            net_delta_grains: item.net_delta,
                            fee_grains: item.fee,
                            confirmed,
                        },
                    );
                }
            }
        }

        let mut sorted: Vec<AddressHistoryEntry> = merged.into_values().collect();
        sorted.sort_by(|a, b| match (a.confirmed, b.confirmed) {
            (false, true) => std::cmp::Ordering::Less,
            (true, false) => std::cmp::Ordering::Greater,
            _ => b
                .height
                .unwrap_or(0)
                .cmp(&a.height.unwrap_or(0))
                .then_with(|| b.timestamp.unwrap_or(0).cmp(&a.timestamp.unwrap_or(0)))
                .then_with(|| a.txid.cmp(&b.txid)),
        });
        Ok(sorted.into_iter().skip(offset).take(limit).collect())
    }

    /// Fetch raw hex transaction by `txid`, returning `None` if unknown (`-32004`).
    pub async fn get_raw_transaction(&self, txid: &str) -> ScrupleResult<Option<String>> {
        match self
            .call::<Value>("blockchain.transaction.get", json!([txid, false]))
            .await
        {
            Ok(Value::String(s)) => Ok(Some(s)),
            Ok(Value::Object(map)) => Ok(map
                .get("hex")
                .and_then(Value::as_str)
                .map(ToString::to_string)),
            Ok(_) => Ok(None),
            Err(ScrupleError::Electrum {
                code: Some(-32004), ..
            }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Broadcast a signed canonical transaction hex; returns `txid`.
    pub async fn broadcast_transaction(
        &self,
        tx_hex: &str,
        fast_fluff: bool,
    ) -> ScrupleResult<String> {
        let params = if fast_fluff {
            json!([tx_hex, true])
        } else {
            json!([tx_hex])
        };
        self.call("blockchain.transaction.broadcast", params).await
    }

    /// Broadcast an Ownership-Proven FSS-RBF `TxBump` hex; returns replacement `txid`.
    pub async fn bump_transaction(&self, bump_hex: &str) -> ScrupleResult<String> {
        self.call("blockchain.transaction.bump", json!([bump_hex]))
            .await
    }

    /// Estimate fee rate in grains/byte clamped to `[MIN_RELAY_FEE_PER_BYTE, max_fee_rate_per_byte]`.
    pub async fn estimate_fee_rate(&self, target_blocks: u32) -> ScrupleResult<u64> {
        let rate: f64 = self
            .call("blockchain.estimatefee", json!([target_blocks.max(1)]))
            .await?;
        if !rate.is_finite() || rate < 0.0 {
            return Err(ScrupleError::Electrum {
                method: "blockchain.estimatefee".into(),
                code: None,
                message: format!("invalid fee rate {rate}"),
            });
        }
        let rounded = (rate.ceil() as u64).max(MIN_RELAY_FEE_PER_BYTE);
        if rounded > self.max_fee_rate_per_byte {
            return Err(ScrupleError::Electrum {
                method: "blockchain.estimatefee".into(),
                code: None,
                message: format!(
                    "estimated fee rate {rounded} grains/B exceeds safety cap {}",
                    self.max_fee_rate_per_byte
                ),
            });
        }
        Ok(rounded)
    }

    /// Fetch active 0-conf double-spend fraud proofs from the server mempool.
    pub async fn get_double_spend_proofs(&self) -> ScrupleResult<Vec<DoubleSpendProofSummary>> {
        let raw: Vec<DsProofDto> = self.call("blockchain.dsproof.list", json!([])).await?;
        let mut out = Vec::with_capacity(raw.len());
        for item in raw {
            out.push(DoubleSpendProofSummary {
                outpoint: parse_outpoint_value(&item.outpoint)?,
                original_txid: item.original_txid.to_ascii_lowercase(),
                conflicting_txid: item.conflicting_txid.map(|s| s.to_ascii_lowercase()),
                raw_hex: item.raw_hex,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::{HttpResponse, TransportError};
    use async_trait::async_trait;

    struct MockElectrumTransport;

    #[async_trait(?Send)]
    impl ScrupleTransport for MockElectrumTransport {
        async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
            if url.ends_with("/health") {
                return Ok(HttpResponse {
                    status: 200,
                    body: br#"{"height":12345,"tip_hash":"abcd","mempool_txs":3}"#.to_vec(),
                });
            }
            Ok(HttpResponse {
                status: 404,
                body: Vec::new(),
            })
        }

        async fn post_json(&self, _url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
            let v: Value = serde_json::from_str(body_json).unwrap();
            if let Some(arr) = v.as_array() {
                let mut res = Vec::new();
                for item in arr {
                    let id = item["id"].as_u64().unwrap();
                    let method = item["method"].as_str().unwrap();
                    let result = match method {
                        "blockchain.address.listunspent" => json!([{
                            "tx_hash": "a".repeat(64),
                            "height": 100,
                            "tx_index": 1,
                            "out_index": 0,
                            "value": 50000,
                            "addr_version": 1,
                            "is_coinbase": false,
                            "mature": true,
                            "spent_in_mempool": false
                        }]),
                        _ => json!({"total": 0, "items": []}),
                    };
                    res.push(json!({"jsonrpc":"2.0","id":id,"result":result}));
                }
                return Ok(HttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&res).unwrap(),
                });
            }
            let id = v["id"].as_u64().unwrap();
            let method = v["method"].as_str().unwrap();
            let result = match method {
                "server.features" => json!({
                    "network": "mainnet",
                    "coinbase_maturity": 100,
                    "dust_floor": 5000,
                    "min_relay_fee_per_byte": 1
                }),
                "blockchain.estimatefee" => json!(2.5),
                _ => Value::Null,
            };
            Ok(HttpResponse {
                status: 200,
                body: serde_json::to_vec(&json!({"jsonrpc":"2.0","id":id,"result":result})).unwrap(),
            })
        }
    }

    #[tokio::test]
    async fn electrum_client_chain_info_fee_and_utxos() {
        let client = ElectrumClient::new(
            "https://electrum.scruple.money",
            Some(Network::Mainnet),
            Arc::new(MockElectrumTransport),
        );
        let info = client.get_chain_info().await.unwrap();
        assert_eq!(info.network, Network::Mainnet);
        assert_eq!(info.height, 12_345);
        assert_eq!(info.dust_floor, 5_000);

        let rate = client.estimate_fee_rate(1).await.unwrap();
        assert_eq!(rate, 3);

        let utxos = client.get_utxos(&[("11".repeat(32), 0)]).await.unwrap();
        assert_eq!(utxos.len(), 1);
        assert_eq!(utxos[0].amount_grains, 50_000);
        assert_eq!(utxos[0].hd_index, 0);
    }

    #[tokio::test]
    async fn electrum_client_rejects_network_mismatch() {
        let client = ElectrumClient::new(
            "https://electrum.scruple.money",
            Some(Network::Testnet),
            Arc::new(MockElectrumTransport),
        );
        assert!(matches!(
            client.get_chain_info().await,
            Err(ScrupleError::NetworkMismatch { .. })
        ));
    }
}
